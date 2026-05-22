use anyhow::{Context, Result, anyhow, bail};
use btleplug::{
    api::{Central, CharPropFlags, Manager as _, Peripheral as _, ScanFilter, WriteType},
    platform::{Adapter, Manager, Peripheral},
};
use clap::{Parser, ValueEnum};
use core::convert::Infallible;
use embedded_bitmap_fonts::spleen::FONT_5x8;
use embedded_graphics::{
    draw_target::DrawTarget,
    geometry::{OriginDimensions, Size},
    pixelcolor::BinaryColor,
    prelude::{Pixel, Point},
};
use futures::StreamExt;
use log::{debug, info};
use std::time::Duration;
use tokio::sync::mpsc;
use uuid::Uuid;

const CMD_CHAR: Uuid = Uuid::from_u128(0x0000ff21_0000_1000_8000_00805f9b34fb);
const DATA_CHAR: Uuid = Uuid::from_u128(0x0000ff22_0000_1000_8000_00805f9b34fb);

const CMD_SET_DATA_OBJECT: u16 = 0x8004;

const NOTIFY_START_SENDING: u8 = 0x01;
const NOTIFY_START_SENDING_RESPONSE: u8 = 0x02;
const NOTIFY_END_SENDING: u8 = 0x03;
const NOTIFY_END_SENDING_RESPONSE: u8 = 0x04;
const NOTIFY_CONTINUE_DATA_TRANSMISSION: u8 = 0xFF;

const OBJECT_COLOR: u16 = 0x0002;
const OBJECT_TEXT: u16 = 0x0003;
const OBJECT_CHARACTER_STRING: u16 = 0x0004;
const OBJECT_WORD_STOCK: u16 = 0x0005;
const OBJECT_TIME: u16 = 0x0007;
const OBJECT_SPECIAL_EFFECTS: u16 = 0x0008;
const OBJECT_FONT: u16 = 0x000D;
const OBJECT_BRIGHTNESS: u16 = 0x000E;
const OBJECT_SCREEN_FLIP_STATE: u16 = 0x000F;

const EFFECT_NONE: u8 = 0;
const EFFECT_SCROLL_UP: u8 = 1;
const EFFECT_SCROLL_DOWN: u8 = 2;
const EFFECT_SCROLL_LEFT: u8 = 3;
const EFFECT_SCROLL_RIGHT: u8 = 4;
const EFFECT_STACK: u8 = 5;
const EFFECT_EXPAND: u8 = 6;
const EFFECT_LASER: u8 = 7;

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Effect {
    None,
    ScrollUp,
    ScrollDown,
    ScrollLeft,
    ScrollRight,
    Stack,
    Expand,
    Laser,
}

impl Effect {
    fn as_byte(self) -> u8 {
        match self {
            Self::None => EFFECT_NONE,
            Self::ScrollUp => EFFECT_SCROLL_UP,
            Self::ScrollDown => EFFECT_SCROLL_DOWN,
            Self::ScrollLeft => EFFECT_SCROLL_LEFT,
            Self::ScrollRight => EFFECT_SCROLL_RIGHT,
            Self::Stack => EFFECT_STACK,
            Self::Expand => EFFECT_EXPAND,
            Self::Laser => EFFECT_LASER,
        }
    }
}

#[derive(Parser, Debug)]
struct Args {
    #[arg(default_value = "HELLO")]
    text: String,

    #[arg(long, default_value = "SpotLED")]
    name_prefix: String,

    #[arg(long, default_value_t = 182)]
    chunk: usize,

    /// Text color as #RRGGBB, RRGGBB, or common names like white/red/green/blue.
    #[arg(long, default_value = "white")]
    color: String,

    /// Panel brightness, 0-100.
    #[arg(long, default_value_t = 100)]
    brightness: u8,

    /// Text effect.
    ///
    /// Possible values: none, scroll-up, scroll-down, scroll-left, scroll-right, stack, expand, laser.
    #[arg(long, value_enum, default_value_t = Effect::None)]
    effect: Effect,
}

#[tokio::main]
async fn main() -> Result<()> {
    env_logger::init();

    let args = Args::parse();
    let color = parse_color(&args.color)?;

    if args.brightness > 100 {
        bail!(
            "invalid brightness {}; use a value from 0 to 100",
            args.brightness
        );
    }

    let manager = Manager::new().await?;

    let adapter = manager
        .adapters()
        .await?
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("no BLE adapter found"))?;

    info!("Scanning...");

    adapter.start_scan(ScanFilter::default()).await?;

    tokio::time::sleep(Duration::from_secs(3)).await;

    let panel = find_panel(&adapter, &args.name_prefix).await?;

    info!("Connecting...");

    panel.connect().await?;

    panel.discover_services().await?;

    let chars = panel.characteristics();

    let cmd = chars
        .iter()
        .find(|c| c.uuid == CMD_CHAR)
        .cloned()
        .ok_or_else(|| anyhow!("command characteristic ff21 not found"))?;

    let data = chars
        .iter()
        .find(|c| c.uuid == DATA_CHAR)
        .cloned()
        .ok_or_else(|| anyhow!("data characteristic ff22 not found"))?;

    if !cmd.properties.contains(CharPropFlags::NOTIFY) {
        return Err(anyhow!(
            "command characteristic ff21 does not support notify"
        ));
    }

    info!("Subscribing to command notifications...");

    panel.subscribe(&cmd).await?;

    let mut notif_stream = panel.notifications().await?;

    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(128);

    tokio::spawn(async move {
        while let Some(n) = notif_stream.next().await {
            let _ = tx.send(n.value).await;
        }
    });

    let mut serial: u16 = 0;

    info!("Uploading glyph objects...");

    let glyph_payload = build_glyph_payload(&args.text);

    send_set_data_object(
        &panel,
        &cmd,
        &data,
        &mut rx,
        serial,
        OBJECT_FONT,
        &glyph_payload,
        args.chunk,
    )
    .await?;

    serial += 1;

    info!("Uploading text/layout objects...");

    let text_payload = build_text_payload(&args.text, color, args.brightness, args.effect);

    send_set_data_object(
        &panel,
        &cmd,
        &data,
        &mut rx,
        serial,
        OBJECT_SCREEN_FLIP_STATE,
        &text_payload,
        args.chunk,
    )
    .await?;

    info!(
        "Sent text: {} color=#{:02X}{:02X}{:02X} brightness={} effect={:?}",
        args.text, color[0], color[1], color[2], args.brightness, args.effect
    );

    Ok(())
}

async fn find_panel(adapter: &Adapter, prefix: &str) -> Result<Peripheral> {
    for p in adapter.peripherals().await? {
        if let Some(props) = p.properties().await?
            && let Some(name) = props.local_name
        {
            debug!("Saw BLE device: {name}");

            if name.starts_with(prefix) {
                info!("Found panel: {name}");

                return Ok(p);
            }
        }
    }

    Err(anyhow!("no panel found with name prefix {:?}", prefix))
}

async fn send_set_data_object(
    panel: &Peripheral,
    cmd: &btleplug::api::Characteristic,
    data: &btleplug::api::Characteristic,
    rx: &mut mpsc::Receiver<Vec<u8>>,
    serial: u16,
    object_number: u16,
    raw_payload: &[u8],
    chunk_size: usize,
) -> Result<()> {
    let outer_body = {
        let mut b = Vec::new();

        b.extend_from_slice(&0u16.to_be_bytes());
        b.extend_from_slice(&object_number.to_be_bytes());
        b.extend_from_slice(&(raw_payload.len() as u32).to_be_bytes());

        b
    };

    let outer = object_frame(CMD_SET_DATA_OBJECT, &outer_body);

    let total_len = outer.len() + raw_payload.len();

    let mut start = Vec::new();

    start.push(10);
    start.push(NOTIFY_START_SENDING);
    start.extend_from_slice(&serial.to_be_bytes());
    start.extend_from_slice(&CMD_SET_DATA_OBJECT.to_be_bytes());
    start.extend_from_slice(&(total_len as u32).to_be_bytes());

    debug!("CMD start: {}", hex::encode_upper(&start));

    panel.write(cmd, &start, WriteType::WithoutResponse).await?;

    wait_for_short(rx, NOTIFY_START_SENDING_RESPONSE, serial).await?;

    let mut combined = outer;

    combined.extend_from_slice(raw_payload);

    let mut offset = 0usize;

    while offset < combined.len() {
        let end = usize::min(offset + chunk_size, combined.len());

        let chunk = &combined[offset..end];

        debug!(
            "DATA chunk offset={} len={}: {}",
            offset,
            chunk.len(),
            hex::encode_upper(chunk)
        );

        panel.write(data, chunk, WriteType::WithoutResponse).await?;

        offset = end;

        if offset < combined.len() {
            wait_for_continue(rx, CMD_SET_DATA_OBJECT).await?;
        }
    }

    let mut finish = Vec::new();

    finish.push(10);
    finish.push(NOTIFY_END_SENDING);
    finish.extend_from_slice(&serial.to_be_bytes());
    finish.extend_from_slice(&CMD_SET_DATA_OBJECT.to_be_bytes());
    finish.extend_from_slice(&(total_len as u32).to_be_bytes());

    debug!("CMD finish: {}", hex::encode_upper(&finish));

    panel
        .write(cmd, &finish, WriteType::WithoutResponse)
        .await?;

    wait_for_short(rx, NOTIFY_END_SENDING_RESPONSE, serial).await?;

    Ok(())
}

async fn wait_for_short(rx: &mut mpsc::Receiver<Vec<u8>>, id: u8, serial: u16) -> Result<()> {
    loop {
        let b = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .context("timed out waiting for notification")?
            .ok_or_else(|| anyhow!("notification stream closed"))?;

        debug!("notify: {}", hex::encode_upper(&b));

        if b.len() >= 5 && b[1] == id && u16::from_be_bytes([b[2], b[3]]) == serial && b[4] == 0 {
            return Ok(());
        }
    }
}

async fn wait_for_continue(rx: &mut mpsc::Receiver<Vec<u8>>, cmd_id: u16) -> Result<()> {
    loop {
        let b = tokio::time::timeout(Duration::from_secs(5), rx.recv())
            .await
            .context("timed out waiting for continue notification")?
            .ok_or_else(|| anyhow!("notification stream closed"))?;

        debug!("notify: {}", hex::encode_upper(&b));

        if b.len() >= 10
            && b[1] == NOTIFY_CONTINUE_DATA_TRANSMISSION
            && u16::from_be_bytes([b[4], b[5]]) == cmd_id
        {
            let offset = u32::from_be_bytes([b[6], b[7], b[8], b[9]]);

            debug!("continue at offset {offset}");

            return Ok(());
        }
    }
}

fn build_glyph_payload(text: &str) -> Vec<u8> {
    let count = text.chars().count();

    let mut out = Vec::new();

    let mut word_stock_body = Vec::new();

    word_stock_body.extend_from_slice(&(count as u16).to_be_bytes());
    word_stock_body.push(0x13);

    out.extend_from_slice(&object_frame(OBJECT_WORD_STOCK, &word_stock_body));

    for ch in text.chars() {
        out.extend_from_slice(&build_font_object(ch));
    }

    out
}

fn build_font_object(ch: char) -> Vec<u8> {
    let rows = glyph_rows(ch);

    let mut body = Vec::new();

    body.extend_from_slice(&[0x01, 0x00]);
    body.extend_from_slice(&[0x0C, 0x00]);
    body.extend_from_slice(&[0x0C, 0x00]);
    body.push(ch as u8);
    body.push(0x18);
    body.extend_from_slice(&[0, 0, 0, 0]);

    for row in rows {
        body.extend_from_slice(&(row as u16).to_be_bytes());
    }

    while body.len() < 32 {
        body.push(0);
    }

    body.truncate(32);

    object_frame(OBJECT_FONT, &body)
}

struct GlyphCapture {
    rows: [u8; 10],
}

impl OriginDimensions for GlyphCapture {
    fn size(&self) -> Size {
        Size::new(5, 8)
    }
}

impl DrawTarget for GlyphCapture {
    type Color = BinaryColor;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<BinaryColor>>,
    {
        for Pixel(p, color) in pixels {
            if color == BinaryColor::On && p.x >= 0 && p.x < 5 && p.y >= 0 && p.y < 8 {
                self.rows[p.y as usize] |= 1 << (7 - p.x as u8);
            }
        }

        Ok(())
    }
}

fn glyph_rows(ch: char) -> [u8; 10] {
    let idx = FONT_5x8.glyph_mapping.index(ch) as u32;

    let mut capture = GlyphCapture { rows: [0; 10] };

    let _ = FONT_5x8.draw_glyph(idx, &mut capture, BinaryColor::On, Point::zero());

    capture.rows
}

fn build_text_payload(text: &str, color: [u8; 3], brightness: u8, effect: Effect) -> Vec<u8> {
    let count = text.chars().count();

    let mut out = Vec::new();

    let mut character_string_body = Vec::new();

    character_string_body.extend_from_slice(&(count as u16).to_be_bytes());
    character_string_body.push(0x01);

    out.extend_from_slice(&object_frame(
        OBJECT_CHARACTER_STRING,
        &character_string_body,
    ));

    for ch in text.chars() {
        out.extend_from_slice(&object_frame(OBJECT_COLOR, &color));

        let code = ch as u16;

        out.extend_from_slice(&object_frame(OBJECT_TEXT, &code.to_be_bytes()));
    }

    out.extend_from_slice(&object_frame(OBJECT_TIME, &[0x00, 0x00, 0xC8]));

    out.extend_from_slice(&object_frame(OBJECT_SPECIAL_EFFECTS, &[effect.as_byte()]));

    out.extend_from_slice(&object_frame(OBJECT_BRIGHTNESS, &[brightness]));

    out
}

fn object_frame(id: u16, body: &[u8]) -> Vec<u8> {
    let total = 4 + 2 + body.len() + 1;

    let mut out = Vec::with_capacity(total);

    out.extend_from_slice(&(total as u32).to_be_bytes());
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(body);

    let c = checksum(&out);

    out.push(c);

    out
}

fn checksum(b: &[u8]) -> u8 {
    let sum: u32 = b.iter().map(|x| *x as u32).sum();

    if sum > 255 {
        ((!sum).wrapping_add(1) & 0xff) as u8
    } else {
        (sum & 0xff) as u8
    }
}

fn parse_color(s: &str) -> Result<[u8; 3]> {
    let color = csscolorparser::parse(s).map_err(|e| anyhow!("invalid color {:?}: {}", s, e))?;

    let [r, g, b, _a] = color.to_rgba8();

    Ok([r, g, b])
}

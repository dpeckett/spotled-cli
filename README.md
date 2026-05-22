# spotled-cli

A small Rust CLI for interacting with [SpotLED](https://led.spotled.xyz/) BLE display panels.

> ⚠️ This project currently implements only a very small subset of the SpotLED protocol, just enough to upload glyphs and display simple text.

## Supported Panels

Known working panels:

* https://aliexpress.com/item/1005008586005381.html

## Usage

```bash
RUST_LOG=info cargo run -- \
  --color "#00FF00" \
  --brightness 75 \
  --effect scroll-left \
  "HELLO WORLD"
```

## Options

* `--color` - Text color (`white`, `red`, `#RRGGBB`, etc.)
* `--brightness` - Brightness from `0-100`
* `--effect` - Text effect (`scroll-up`, `scroll-down`, etc.)
* `--name-prefix` - BLE device name prefix to scan for

## Notes

This is an experimental reverse-engineering project and is not affiliated with SpotLED.
# AruanREC

A light gameplay recorder with a phone remote, written in Rust.

It sits next to the clock and does nothing until a recording starts. The picture
stays on the graphics card from the screen to the video encoder, so a game loses
very little.

- Record, pause, resume and stop on the computer or on the phone
- Whole screen or only the game, up to 4K and 120 frames per second
- H.264, HEVC or AV1 from the encoder of the graphics card, sound as AAC
- Microphone on its own sound track, if wanted
- Files stay playable after a crash

## Systems

| System  | State                          |
| ------- | ------------------------------ |
| Windows 11 | works                       |
| macOS   | shared part only, not recording yet |
| Linux   | shared part only, not recording yet |

## Use

`cargo build --release` makes `target/release/aruanrec.exe`. After the start, the
icon next to the clock opens the window. Windows asks once whether the program
may use the network. The phone needs that, private networks are enough.

*Settings*, *Start with Windows* starts the icon together with the computer.

To add a phone, choose *Phones*, *Connect a phone* and scan the code. The phone
has to be in the same network. The connection is not encrypted, so use it in a
network you trust.

The page on the phone moves to the name of the computer (`NAME.local`) if the
phone understands such names. Then an icon on the home screen keeps working when
the router gives the computer a new address.

Settings are in `%APPDATA%\AruanREC\settings.json`.

## Code

Everything is shared except `src/platform`. A new system needs one module there
that delivers encoded pictures and sound blocks.

- `control.rs` starts and stops recordings
- `timeline.rs` cuts out pauses, `pacer.rs` and `sound.rs` keep the time
- `file.rs`, `mp4.rs` and `nal.rs` write the file
- `server.rs` and `web/index.html` are the window and the phone remote

`examples/scene.rs` shows a test picture and `examples/record.rs` records it.

## License

Copyright (c) 2026 aruantec

AruanREC is licensed under the [PolyForm Noncommercial License 1.0.0](LICENSE).

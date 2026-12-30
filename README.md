# AruanREC

A light gameplay recorder with a phone remote, written in Rust.

It sits next to the clock and waits for a recording to start. The picture
stays on the graphics card from the screen to the video encoder, so a game loses
very little.

- Record, pause, resume and stop on the computer or on the phone, with optional sound cues
- Crop the taskbar out of display recordings and keep the phone remote awake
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

`cargo build --release` makes `target/release/aruanrec.exe`. Launch it to open the
controls. Closing the window leaves the recorder running in the tray. Click the
icon next to the clock to reopen it. Windows asks once whether the program
may use the network. The phone needs that, private networks are enough.

*Settings*, *Start with Windows* starts the icon together with the computer.

To add a phone, choose *Phones*, *Connect a phone* and scan the code. The phone
has to be in the same network. The connection is not encrypted, so use it in a
network you trust.

The page on the phone moves to the name of the computer (`NAME.local`) if the
phone understands such names. Then an icon on the home screen keeps working when
the router gives the computer a new address.

The PC and phone share a full-window interface. *Main* brings you back to
the recorder. *Pause* and *Resume* continue in one MP4 file.
The Eclipse dial makes one revolution per minute of recording and freezes
during pauses. The small waveform indicates recording activity. It does
not measure volume or send audio to the phone. On another tab, click the
elapsed time in the header to return to *Main*.

- *Exclude taskbar* is off by default. Turn it on before starting a display
  recording. The encoder uses the display work area, which can also exclude
  other docked bars. The crop stays fixed until you stop, even in fullscreen.
  Game-only capture already excludes the desktop.
- *Start & stop sounds* is on by default. Windows plays the cues outside the
  recording interval. Tap the phone remote once to enable browser audio.
- *Keep phone awake* is on by default while recording or paused. Keep the
  remote visible. On local HTTP the phone plays a muted, locally drawn video
  as a fallback. Browser and battery settings can still allow sleep.
- The Windows *Main* tab previews the selected source automatically, up to
  960 × 540 at 60 fps. It sends scaled NV12 frames over loopback to Edge
  for display with WebCodecs. During a recording it reuses the captured frames.
  Minimizing, switching tabs or closing the window stops the local preview
  while the recording continues. No preview window opens at Windows sign-in.
- The phone dedicates the main view to the animated dial and recording
  controls. The desktop preview is local to the PC. No screen images are
  sent to the phone.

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

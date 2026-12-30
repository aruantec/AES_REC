//! The recorder as an icon next to the clock.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::sync::Arc;

#[cfg(not(windows))]
use aruanrec::{control::Recorder, server::Server};
use aruanrec::{platform, settings::Store};

fn main() {
    let store = Arc::new(Store::open(platform::config_folder().join("settings.json")));
    run(store);
}

#[cfg(not(windows))]
fn run(store: Arc<Store>) {
    let recorder = Recorder::new(store.clone(), |_| ());
    match Server::start(recorder, store) {
        Ok(server) => {
            println!("{}", server.local_page());
            loop {
                std::thread::park();
            }
        }
        Err(error) => eprintln!("The page cannot start: {error}"),
    }
}

#[cfg(windows)]
fn run(store: Arc<Store>) {
    tray::run(store);
}

#[cfg(windows)]
mod tray {
    use std::sync::Arc;

    use aruanrec::{
        control::{Command, Phase, Recorder},
        platform,
        server::Server,
        settings::Store,
    };
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent,
        menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
    };
    use windows::{
        Win32::{
            Foundation::{ERROR_ALREADY_EXISTS, GetLastError, LPARAM, WPARAM},
            System::Threading::{CreateMutexW, GetCurrentThreadId},
            UI::{
                HiDpi::{
                    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
                },
                WindowsAndMessaging::{
                    DispatchMessageW, GetMessageW, MB_ICONERROR, MSG, MessageBoxW, PostQuitMessage,
                    PostThreadMessageW, TranslateMessage, WM_APP,
                },
            },
        },
        core::{HSTRING, w},
    };

    /// Tells the main thread that the icon has to change.
    const CHANGED: u32 = WM_APP + 1;

    fn complain(text: &str) {
        // SAFETY: Both texts end with a zero and live longer than the call.
        unsafe {
            MessageBoxW(None, &HSTRING::from(text), w!("AruanREC"), MB_ICONERROR);
        }
    }

    pub fn run(store: Arc<Store>) {
        // SAFETY: Plain calls at the start of the program. The mutex is kept
        // until the program ends, and Windows removes it then.
        let (main, second) = unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let _ = CreateMutexW(None, false, w!("AruanREC is running"));
            (GetCurrentThreadId(), GetLastError() == ERROR_ALREADY_EXISTS)
        };
        let config = store.get();
        if second {
            if std::env::args().any(|arg| arg == platform::BACKGROUND) {
                return;
            }
            let (port, key) = (config.port, config.key);
            platform::open_window(&format!("http://127.0.0.1:{port}/#key={key}"));
            return;
        }

        let recorder = Recorder::new(store.clone(), move |phase| {
            // SAFETY: A message to our own thread, without any pointers.
            unsafe {
                let _ = PostThreadMessageW(main, CHANGED, WPARAM(phase as usize), LPARAM(0));
            }
        });
        let server = match Server::start(recorder.clone(), store) {
            Ok(server) => server,
            Err(error) => {
                return complain(&format!(
                    "The page for the settings and the phone cannot start: {error}\n\n\
                     Another program may use port {}. You can change the number in\n{}",
                    config.port,
                    platform::config_folder().join("settings.json").display()
                ));
            }
        };

        let item = |text, enabled| MenuItem::new(text, enabled, None);
        let start = item("Start recording", true);
        let pause = item("Pause", false);
        let stop = item("Stop and save", false);
        let page = item("Open AruanREC", true);
        let folder = item("Open recordings", true);
        let quit = item("Quit", true);
        let menu = Menu::new();
        let (first, second) = (
            PredefinedMenuItem::separator(),
            PredefinedMenuItem::separator(),
        );
        let built = menu.append_items(&[
            &start, &pause, &stop, &first, &page, &folder, &second, &quit,
        ]);
        let icon = built.map_err(|error| error.to_string()).and_then(|()| {
            TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false)
                .with_tooltip("AruanREC")
                .with_icon(dot(Phase::Idle))
                .build()
                .map_err(|error| error.to_string())
        });
        let icon = match icon {
            Ok(icon) => icon,
            Err(error) => return complain(&format!("The icon cannot be shown: {error}")),
        };

        let ids = [&start, &pause, &stop, &page, &folder, &quit].map(|item| item.id().clone());
        let (own, control) = (server.clone(), recorder.clone());
        MenuEvent::set_event_handler(Some(Arc::new(move |event: MenuEvent| {
            let chosen = ids.iter().position(|id| *id == event.id);
            match chosen {
                Some(0) => control.send(Command::Start),
                Some(1) => control.send(match control.status().phase {
                    Phase::Paused => Command::Resume,
                    _ => Command::Pause,
                }),
                Some(2) => control.send(Command::Stop),
                Some(3) => platform::open_window(&own.local_page()),
                Some(4) => {
                    let folder = own.store.get().settings.folder;
                    let _ = std::fs::create_dir_all(&folder);
                    platform::open(&folder.to_string_lossy());
                }
                // SAFETY: Ends the loop below, menus call from that thread.
                Some(5) => unsafe { PostQuitMessage(0) },
                _ => {}
            }
        })));
        let own = server.clone();
        TrayIconEvent::set_event_handler(Some(move |event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                platform::open_window(&own.local_page());
            }
        }));

        if !std::env::args().any(|arg| arg == platform::BACKGROUND) {
            platform::open_window(&server.local_page());
        }
        let mut message = MSG::default();
        // SAFETY: The usual message loop with a structure of our own.
        while unsafe { GetMessageW(&mut message, None, 0, 0) }.as_bool() {
            if message.hwnd.is_invalid() && message.message == CHANGED {
                let phase = recorder.status().phase;
                let busy = matches!(phase, Phase::Recording | Phase::Paused);
                start.set_enabled(phase == Phase::Idle);
                pause.set_enabled(busy);
                stop.set_enabled(busy);
                pause.set_text(if phase == Phase::Paused {
                    "Resume"
                } else {
                    "Pause"
                });
                let _ = icon.set_icon(Some(dot(phase)));
                let _ = icon.set_tooltip(Some(match phase {
                    Phase::Recording => "AruanREC – recording",
                    Phase::Paused => "AruanREC – paused",
                    _ => "AruanREC",
                }));
                continue;
            }
            // SAFETY: The message was filled by the call above.
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        recorder.quit();
    }

    /// A ring when nothing runs, a full dot while recording, two bars for a
    /// pause. The shape alone tells the state, the colour only helps.
    fn dot(phase: Phase) -> Icon {
        const SIDE: usize = 32;
        let cover = |distance: f32| (0.5 - distance).clamp(0.0, 1.0);
        let mut pixels = Vec::with_capacity(SIDE * SIDE * 4);
        for y in 0..SIDE {
            for x in 0..SIDE {
                let (x, y) = (x as f32 - 15.5, y as f32 - 15.5);
                let far = x.hypot(y);
                let ring = cover((far - 13.0).abs() - 1.6);
                let (inner, colour) = match phase {
                    Phase::Recording => (cover(far - 9.0), [240, 62, 62]),
                    Phase::Paused => {
                        let bar = ((x.abs() - 4.0).abs() - 2.0).max(y.abs() - 7.0);
                        (cover(bar), [245, 184, 61])
                    }
                    _ => (cover(far - 5.0), [150, 156, 168]),
                };
                pixels.extend(colour);
                pixels.push((ring.max(inner) * 255.0) as u8);
            }
        }
        Icon::from_rgba(pixels, SIDE as u32, SIDE as u32).expect("the size fits")
    }
}

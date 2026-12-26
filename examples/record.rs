//! Records the test scene for some seconds, for measurements.
//!
//! `record SECONDS FOLDER [codec=hevc] [rate=60] [height=0] [pause]`
//! It records nothing but the window of the test scene.

use std::{sync::Arc, thread::sleep, time::Duration};

use aruanrec::{
    control::{Command, Phase, Recorder},
    settings::{Source, Store},
};

fn main() {
    // SAFETY: No other thread is running yet.
    unsafe { std::env::set_var("ARUANREC_WINDOW", "Test scene") };
    let args: Vec<String> = std::env::args().skip(1).collect();
    let seconds: f64 = args[0].parse().expect("seconds");
    let folder = std::path::absolute(&args[1]).expect("folder");
    let store = Arc::new(Store::open(folder.join("test-settings.json")));
    let change = |config: &mut aruanrec::settings::Config| {
        let mut all = serde_json::to_value(&config.settings).unwrap();
        all["folder"] = folder.to_string_lossy().into();
        for pair in args[2..].iter().filter_map(|arg| arg.split_once('=')) {
            all[pair.0] = serde_json::from_str(pair.1).unwrap_or(pair.1.into());
        }
        config.settings = serde_json::from_value(all).unwrap();
        if !args.iter().any(|arg| arg == "source=screen") {
            config.settings.source = Source::Window;
        }
    };
    store.change(change).unwrap();

    let recorder = Recorder::new(store, |_| ());
    recorder.send(Command::Start);
    let wait = |wanted: &[Phase]| {
        while !wanted.contains(&recorder.status().phase) {
            sleep(Duration::from_millis(5));
        }
        recorder.status()
    };
    while recorder.status().version == 0 {
        sleep(Duration::from_millis(1));
    }
    let status = wait(&[Phase::Recording, Phase::Idle]);
    if status.phase == Phase::Idle {
        println!("{:?}", status.notice);
        std::process::exit(1);
    }
    let begun = std::time::Instant::now();
    let part = Duration::from_secs_f64(seconds / 2.0);
    sleep(part);
    if args.iter().any(|arg| arg == "pause") {
        recorder.send(Command::Pause);
        sleep(Duration::from_millis(1700));
        recorder.send(Command::Resume);
    }
    // The recording also ends by itself when the scene is closed.
    let end = std::time::Instant::now() + part;
    while std::time::Instant::now() < end && recorder.status().phase != Phase::Idle {
        sleep(Duration::from_millis(5));
    }
    recorder.send(Command::Stop);
    let asked = begun.elapsed().as_secs_f64();
    sleep(Duration::from_millis(20));
    let status = wait(&[Phase::Idle]);
    println!("{}", serde_json::to_string(&status).unwrap());
    let all = begun.elapsed().as_secs_f64();
    println!("processor {:.3} s", processor_time());
    println!("asked to stop after {asked:.3} s, saved after {all:.3} s");
}

/// Seconds of one processor core that this program has used.
#[cfg(windows)]
fn processor_time() -> f64 {
    use windows::Win32::{
        Foundation::FILETIME,
        System::Threading::{GetCurrentProcess, GetProcessTimes},
    };
    let mut times = [FILETIME::default(); 4];
    let [created, ended, kernel, user] = &mut times;
    // SAFETY: Fills four structures of our own.
    unsafe { GetProcessTimes(GetCurrentProcess(), created, ended, kernel, user) }.unwrap();
    let ticks = |time: &FILETIME| {
        f64::from(time.dwHighDateTime) * 4_294_967_296.0 + f64::from(time.dwLowDateTime)
    };
    (ticks(kernel) + ticks(user)) / 1e7
}

#[cfg(not(windows))]
fn processor_time() -> f64 {
    0.0
}

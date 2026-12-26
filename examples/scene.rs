//! A window with a known picture, for tests of the recorder.
//!
//! `scene SECONDS [load=N] [sync] [click] [behind] [size=1920x1080]`
//! The upper left shows a counter as 16 black or white fields, so a recording
//! tells which pictures it holds. `load` keeps the graphics card busy, `sync`
//! waits for the screen, `click` flashes together with a very quiet sound.
//! `behind` opens the window below all others, so that it is in nobody's way.
//! At the end it prints how long the pictures took.

#[cfg(not(windows))]
fn main() {}

#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    scene::run()
}

#[cfg(windows)]
mod scene {
    use std::{
        sync::atomic::{AtomicBool, AtomicI64, Ordering},
        thread,
        time::Instant,
    };

    use aruanrec::platform::now;
    use windows::{
        Win32::{
            Foundation::{HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, WPARAM},
            Graphics::{
                Direct3D::{
                    D3D_DRIVER_TYPE_HARDWARE, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, Fxc::D3DCompile,
                },
                Direct3D11::*,
                Dxgi::{Common::*, *},
            },
            Media::Audio::*,
            System::{
                Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx},
                LibraryLoader::GetModuleHandleW,
            },
            UI::{
                HiDpi::{
                    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
                },
                WindowsAndMessaging::*,
            },
        },
        core::{Interface, Result, s, w},
    };

    const SHADER: &str = "
cbuffer Values : register(b0) { uint count; uint load; float flash; float wide; };
float4 corner(uint id : SV_VertexID) : SV_Position {
    return float4(float2(id == 2 ? 3 : -1, id == 1 ? 3 : -1), 0, 1);
}
float4 pixel(float4 at : SV_Position) : SV_Target {
    if (at.y < 32 && at.x < 512) return (count >> uint(at.x / 32)) & 1;
    if (at.y < 96 && at.x < 512) return float4(1, 0, 0, 1);
    float v = at.x * 0.01 + count * 0.05;
    [loop] for (uint i = 0; i < load; i++) v = sin(v * 1.7 + at.y * 0.001) * 2;
    float3 color = 0.5 + 0.5 * sin(float3(0, 2, 4) + v + at.y * 0.004);
    if (abs(at.x - fmod(count * 12.0, wide)) < 12) color = 1;
    return float4(lerp(color, 1, flash), 1);
}";

    static FLASH: AtomicI64 = AtomicI64::new(i64::MAX);
    static END: AtomicBool = AtomicBool::new(false);

    unsafe extern "system" fn handle(window: HWND, kind: u32, a: WPARAM, b: LPARAM) -> LRESULT {
        unsafe { DefWindowProcW(window, kind, a, b) }
    }

    /// Plays a click every second and announces when it is heard.
    fn click() -> Result<()> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
            let list: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = list.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 2,
                nSamplesPerSec: 48_000,
                nAvgBytesPerSec: 192_000,
                nBlockAlign: 4,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            let flags =
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 1_000_000, 0, &format, None)?;
            let size = client.GetBufferSize()?;
            let render: IAudioRenderClient = client.GetService()?;
            let clock: IAudioClock = client.GetService()?;
            client.Start()?;
            let rate = clock.GetFrequency()?;
            let mut written = 0u64;
            while !END.load(Ordering::Relaxed) {
                let room = size - client.GetCurrentPadding()?;
                if room > 0 {
                    let data = render.GetBuffer(room)?.cast::<[i16; 2]>();
                    for index in 0..room as usize {
                        let phase = (written + index as u64) % 48_000;
                        let loud = if phase < 480 { 250.0 } else { 0.0 };
                        let value = (phase as f32 * 0.13).sin() * loud;
                        data.add(index).write([value as i16; 2]);
                    }
                    render.ReleaseBuffer(room, 0)?;
                    written += u64::from(room);
                }
                let (mut position, mut time) = (0, 0);
                clock.GetPosition(&mut position, Some(&mut time))?;
                let played = position as f64 / rate as f64;
                let rest = played.ceil() - played;
                FLASH.store(time as i64 + (rest * 1e7) as i64, Ordering::Relaxed);
                thread::sleep(std::time::Duration::from_millis(5));
            }
            client.Stop()
        }
    }

    pub fn run() -> Result<()> {
        let args: Vec<String> = std::env::args().skip(1).collect();
        let value = |name: &str| {
            args.iter()
                .find_map(|arg| arg.strip_prefix(name)?.strip_prefix('='))
        };
        let seconds: f64 = args[0].parse().expect("seconds");
        let load: u32 = value("load").map_or(0, |load| load.parse().unwrap());
        let sync = args.iter().any(|arg| arg == "sync");
        let sound = args.iter().any(|arg| arg == "click");
        let sound = sound.then(|| thread::spawn(click));

        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let (width, height) = match value("size").and_then(|size| size.split_once('x')) {
                Some((width, height)) => (width.parse().unwrap(), height.parse().unwrap()),
                None => (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)),
            };
            let instance: HINSTANCE = GetModuleHandleW(None)?.into();
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(handle),
                hInstance: instance,
                lpszClassName: w!("scene"),
                ..Default::default()
            });
            let behind = args.iter().any(|arg| arg == "behind");
            let (style, shown) = if behind {
                (WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, WINDOW_STYLE(0))
            } else {
                (WS_EX_TOPMOST, WS_VISIBLE)
            };
            let window = CreateWindowExW(
                style,
                w!("scene"),
                w!("Test scene"),
                WS_POPUP | shown,
                0,
                0,
                width,
                height,
                None,
                None,
                Some(instance),
                None,
            )?;
            if behind {
                let how = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
                SetWindowPos(window, Some(HWND_BOTTOM), 0, 0, 0, 0, how)?;
            } else {
                let _ = SetForegroundWindow(window);
            }

            let layout = DXGI_SWAP_CHAIN_DESC {
                BufferDesc: DXGI_MODE_DESC {
                    Width: width as u32,
                    Height: height as u32,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    ..Default::default()
                },
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 3,
                OutputWindow: window,
                Windowed: true.into(),
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                Flags: DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32,
            };
            let (mut chain, mut device, mut context) = (None, None, None);
            D3D11CreateDeviceAndSwapChain(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                Default::default(),
                None,
                D3D11_SDK_VERSION,
                Some(&layout),
                Some(&mut chain),
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let (chain, device, context) = (chain.unwrap(), device.unwrap(), context.unwrap());
            let compile = |entry, model| {
                let mut code = None;
                D3DCompile(
                    SHADER.as_ptr().cast(),
                    SHADER.len(),
                    None,
                    None,
                    None,
                    entry,
                    model,
                    0,
                    0,
                    &mut code,
                    None,
                )?;
                let code = code.unwrap();
                let start = code.GetBufferPointer().cast::<u8>();
                Result::Ok(std::slice::from_raw_parts(start, code.GetBufferSize()).to_vec())
            };
            let (mut corner, mut pixel, mut values, mut view) = (None, None, None, None);
            device.CreateVertexShader(
                &compile(s!("corner"), s!("vs_5_0"))?,
                None,
                Some(&mut corner),
            )?;
            device.CreatePixelShader(
                &compile(s!("pixel"), s!("ps_5_0"))?,
                None,
                Some(&mut pixel),
            )?;
            let size = D3D11_BUFFER_DESC {
                ByteWidth: 16,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            device.CreateBuffer(&size, None, Some(&mut values))?;
            let back: ID3D11Texture2D = chain.GetBuffer(0)?;
            device.CreateRenderTargetView(&back, None, Some(&mut view))?;
            let values = values.unwrap();
            context.VSSetShader(corner.as_ref(), None);
            context.PSSetShader(pixel.as_ref(), None);
            context.PSSetConstantBuffers(0, Some(&[Some(values.clone())]));
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                Width: width as f32,
                Height: height as f32,
                MaxDepth: 1.0,
                ..Default::default()
            }]));
            // As in most games, two pictures may wait at the graphics card.
            let waiting = if sync { 2 } else { 1 };
            device
                .cast::<IDXGIDevice1>()?
                .SetMaximumFrameLatency(waiting)?;

            let start = Instant::now();
            let mut before = start;
            let mut times = Vec::new();
            let mut message = MSG::default();
            let mut flash_until = 0;
            for count in 0u32.. {
                if start.elapsed().as_secs_f64() > seconds {
                    break;
                }
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
                let time = now();
                let due = FLASH.load(Ordering::Relaxed);
                if time >= due && time < due + 500_000 && flash_until != due + 1_000_000 {
                    if args.iter().any(|arg| arg == "times") {
                        eprintln!("due {due} drawn {time}");
                    }
                    flash_until = due + 1_000_000;
                }
                let flash = f32::from(time < flash_until);
                let data = [count, load, flash.to_bits(), (width as f32).to_bits()];
                context.UpdateSubresource(&values, 0, None, data.as_ptr().cast(), 0, 0);
                context.OMSetRenderTargets(Some(&[view.clone()]), None);
                context.Draw(3, 0);
                let (wait, flags) = if sync {
                    (1, DXGI_PRESENT(0))
                } else {
                    (0, DXGI_PRESENT_ALLOW_TEARING)
                };
                chain.Present(wait, flags).ok()?;
                let end = Instant::now();
                times.push((end - before).as_secs_f64() * 1000.0);
                before = end;
            }
            END.store(true, Ordering::Relaxed);
            if let Some(sound) = sound {
                sound.join().unwrap()?;
            }

            // The first second holds the start of everything.
            let mut passed = 0.0;
            times.retain(|time| {
                passed += time;
                passed > 1000.0
            });
            let average = times.iter().sum::<f64>() / times.len() as f64;
            times.sort_by(f64::total_cmp);
            let at = |part: f64| times[(times.len() as f64 * part) as usize];
            println!(
                "{{\"pictures\":{},\"average\":{average:.3},\"middle\":{:.3},\"p99\":{:.3},\"p999\":{:.3}}}",
                times.len(),
                at(0.5),
                at(0.99),
                at(0.999)
            );
        }
        Ok(())
    }
}

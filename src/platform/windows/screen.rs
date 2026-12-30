//! Takes pictures from Windows and converts them for the video encoder.
//! Only the scaled preview requested by a visible viewer leaves graphics memory.

use windows::{
    Foundation::TypedEventHandler,
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem,
            GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{HMODULE, LUID, RECT},
        Graphics::{
            Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0},
            Direct3D11::*,
            Dxgi::{Common::*, *},
            Gdi::HMONITOR,
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
    },
    core::{IInspectable, Interface, Result, factory},
};

use super::Target;
use crate::timeline::SECOND;

/// Pictures that Windows may have on their way to us.
const POOL: i32 = 4;
/// Pictures that may wait in the encoder.
pub const RING: usize = 10;
const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

pub struct Graphics {
    pub device: ID3D11Device,
    context: ID3D11DeviceContext,
    shared: IDirect3DDevice,
    pub card: LUID,
    /// The number of the company that made the graphics chip.
    pub maker: u32,
}

impl Graphics {
    /// Opens the graphics card that drives this screen.
    pub fn open(monitor: HMONITOR) -> Result<Self> {
        // SAFETY: Plain creation calls. All results are checked.
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            let mut found = None;
            'cards: for index in 0.. {
                let Ok(card) = factory.EnumAdapters1(index) else {
                    break;
                };
                for output in 0.. {
                    let Ok(output) = card.EnumOutputs(output) else {
                        break;
                    };
                    if output.GetDesc()?.Monitor == monitor {
                        found = Some(card);
                        break 'cards;
                    }
                }
            }
            let card: Option<IDXGIAdapter> = found.map(|card| card.cast()).transpose()?;
            let kind = match card {
                Some(_) => D3D_DRIVER_TYPE_UNKNOWN,
                None => D3D_DRIVER_TYPE_HARDWARE,
            };
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                card.as_ref(),
                kind,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
            let device: ID3D11Device = device.expect("the call has succeeded");
            let context: ID3D11DeviceContext = context.expect("the call has succeeded");
            // The encoder uses the same device from its own threads.
            let guard: ID3D11Multithread = context.cast()?;
            let _ = guard.SetMultithreadProtected(true);
            let dxgi: IDXGIDevice = device.cast()?;
            let shared = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
            let about = dxgi.GetAdapter()?.GetDesc()?;
            Ok(Self {
                device,
                context,
                shared,
                card: about.AdapterLuid,
                maker: about.VendorId,
            })
        }
    }
}

pub fn item(target: &Target) -> Result<GraphicsCaptureItem> {
    let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    // SAFETY: An invalid handle gives an error.
    unsafe {
        match target.window {
            Some(window) => interop.CreateForWindow(window),
            None => interop.CreateForMonitor(target.monitor),
        }
    }
}

/// A running capture. Windows works for it only while it exists.
pub struct Stream {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
}

impl Stream {
    pub fn start(
        graphics: &Graphics,
        item: &GraphicsCaptureItem,
        rate: u32,
        cursor: bool,
        arrived: impl Fn() + Send + 'static,
    ) -> Result<Self> {
        let size = item.Size()?;
        let pool =
            Direct3D11CaptureFramePool::CreateFreeThreaded(&graphics.shared, FORMAT, POOL, size)?;
        pool.FrameArrived(&TypedEventHandler::<_, IInspectable>::new(move |_, _| {
            arrived();
            Ok(())
        }))?;
        let session = pool.CreateCaptureSession(item)?;
        session.SetIsCursorCaptureEnabled(cursor)?;
        // Older versions of Windows do not know the following two.
        let _ = session.SetIsBorderRequired(false);
        // On a fast screen, Windows does not even copy what is not needed.
        let _ = session.SetMinUpdateInterval(windows::Foundation::TimeSpan {
            Duration: SECOND * 3 / 4 / i64::from(rate),
        });
        session.StartCapture()?;
        Ok(Self {
            pool,
            session,
            size,
        })
    }

    pub fn next(&self) -> Option<Direct3D11CaptureFrame> {
        self.pool.TryGetNextFrame().ok()
    }

    /// Follows a window or a screen that has changed its size.
    pub fn follow(&mut self, graphics: &Graphics, size: SizeInt32) -> Result<()> {
        if size != self.size && size.Width > 0 && size.Height > 0 {
            self.size = size;
            self.pool.Recreate(&graphics.shared, FORMAT, POOL, size)?;
        }
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// The same crop is used to size the output and to select the GPU source.
#[derive(Clone, Copy, Default)]
pub(super) struct Crop(pub Option<(RECT, (u32, u32))>);

impl Crop {
    pub(super) fn for_target(
        target: &Target,
        exclude_taskbar: bool,
    ) -> std::result::Result<Self, String> {
        if exclude_taskbar && target.window.is_none() {
            Ok(Self(Some(super::system::work_area(target.monitor)?)))
        } else {
            Ok(Self::default())
        }
    }

    pub fn region(self, width: u32, height: u32) -> (RECT, (u32, u32)) {
        let Some((work, full)) = self.0 else {
            return (area(0, 0, width, height), (width, height));
        };
        let from = stretch(work, full, (width, height));
        let w = (from.right - from.left).max(1) as u32;
        let h = (from.bottom - from.top).max(1) as u32;
        (from, (w, h))
    }
}

/// Converts pictures to the colour format of the encoder and to the size of
/// the recording. The video part of the graphics card does the work.
pub struct Converter {
    device: ID3D11VideoDevice,
    context: ID3D11VideoContext1,
    pub ring: Vec<ID3D11Texture2D>,
    /// Size of the pictures for the encoder.
    size: (u32, u32),
    /// Size of the recording, which has the right shape.
    shown: (u32, u32),
    pub(super) crop: Crop,
    rate: u32,
    current: Option<Machine>,
}

struct Machine {
    source: (u32, u32),
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    outputs: Vec<ID3D11VideoProcessorOutputView>,
}

impl Converter {
    pub fn new(
        graphics: &Graphics,
        size: (u32, u32),
        shown: (u32, u32),
        crop: Crop,
        rate: u32,
        preview: bool,
    ) -> Result<Self> {
        let layout = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_RENDER_TARGET | D3D11_BIND_VIDEO_ENCODER).0 as u32,
            ..Default::default()
        };
        // Not every driver wants the hint that an encoder reads the picture.
        let plain = D3D11_TEXTURE2D_DESC {
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..layout
        };
        let mut ring = Vec::new();
        for _ in 0..if preview { 1 } else { RING } {
            let mut texture = None;
            // SAFETY: The description is complete and the result is checked.
            unsafe {
                let create =
                    |layout, texture| graphics.device.CreateTexture2D(layout, None, Some(texture));
                if preview {
                    create(&plain, &mut texture)?;
                } else {
                    create(&layout, &mut texture).or_else(|_| create(&plain, &mut texture))?;
                }
            }
            ring.push(texture.expect("the call has succeeded"));
        }
        Ok(Self {
            device: graphics.device.cast()?,
            context: graphics.context.cast()?,
            ring,
            size,
            shown,
            crop,
            rate,
            current: None,
        })
    }

    /// Writes one captured picture into a place of the ring.
    pub fn convert(&mut self, frame: &Direct3D11CaptureFrame, place: usize) -> Result<()> {
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let content = frame.ContentSize()?;
        // SAFETY: All objects belong to the same device and stay alive until
        // the driver has taken over the work, which it counts itself.
        unsafe {
            let texture: ID3D11Texture2D = access.GetInterface()?;
            let mut layout = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut layout);
            let source = (layout.Width, layout.Height);
            if self.current.as_ref().is_none_or(|m| m.source != source) {
                self.current = Some(self.prepare(source)?);
            }
            let machine = self.current.as_ref().expect("it was just prepared");

            // A window that has just grown is cut off until the next picture.
            let width = (content.Width.max(1) as u32).min(source.0);
            let height = (content.Height.max(1) as u32).min(source.1);
            let (from, visible) = self.crop.region(width, height);
            let to = stretch(fit(visible, self.shown), self.shown, self.size);
            let context = &self.context;
            let processor = &machine.processor;
            context.VideoProcessorSetStreamSourceRect(processor, 0, true, Some(&from));
            context.VideoProcessorSetStreamDestRect(processor, 0, true, Some(&to));

            let view = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut input = None;
            self.device.CreateVideoProcessorInputView(
                &texture,
                &machine.enumerator,
                &view,
                Some(&mut input),
            )?;
            let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(input),
                ..Default::default()
            }];
            let output = &machine.outputs[place];
            let result = context.VideoProcessorBlt(processor, output, 0, &streams);
            std::mem::ManuallyDrop::drop(&mut streams[0].pInputSurface);
            result
        }
    }

    fn prepare(&self, source: (u32, u32)) -> Result<Machine> {
        let rate = DXGI_RATIONAL {
            Numerator: self.rate,
            Denominator: 1,
        };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: source.0,
            InputHeight: source.1,
            OutputFrameRate: rate,
            OutputWidth: self.size.0,
            OutputHeight: self.size.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        // SAFETY: Plain creation calls with complete descriptions.
        unsafe {
            let enumerator = self.device.CreateVideoProcessorEnumerator(&content)?;
            let processor = self.device.CreateVideoProcessor(&enumerator, 0)?;
            let view = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut outputs = Vec::new();
            for texture in &self.ring {
                let mut output = None;
                self.device.CreateVideoProcessorOutputView(
                    texture,
                    &enumerator,
                    &view,
                    Some(&mut output),
                )?;
                outputs.push(output.expect("the call has succeeded"));
            }
            let context = &self.context;
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            context.VideoProcessorSetStreamFrameFormat(
                &processor,
                0,
                D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            );
            context.VideoProcessorSetStreamColorSpace1(
                &processor,
                0,
                DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            );
            context.VideoProcessorSetOutputColorSpace1(
                &processor,
                DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709,
            );
            let black = D3D11_VIDEO_COLOR {
                Anonymous: D3D11_VIDEO_COLOR_0 {
                    RGBA: D3D11_VIDEO_COLOR_RGBA {
                        A: 1.0,
                        ..Default::default()
                    },
                },
            };
            context.VideoProcessorSetOutputBackgroundColor(&processor, false, &black);
            Ok(Machine {
                source,
                enumerator,
                processor,
                outputs,
            })
        }
    }
}

/// Downscale to a separate NV12 surface. The recording thread only polls
/// completed transfers and never waits on the preview.
pub(super) struct Thumbnail {
    small: Converter,
    staging: ID3D11Texture2D,
    pending: bool,
}

impl Thumbnail {
    pub const DESKTOP: (u32, u32) = (960, 540);

    pub fn new(graphics: &Graphics, crop: Crop, size: (u32, u32)) -> Result<Self> {
        let small = Converter::new(graphics, size, size, crop, super::preview::FPS, true)?;
        let mut layout = D3D11_TEXTURE2D_DESC::default();
        let mut staging = None;
        // SAFETY: Staging and output have the same size, sample count and format.
        unsafe {
            small.ring[0].GetDesc(&mut layout);
            layout.Usage = D3D11_USAGE_STAGING;
            layout.BindFlags = 0;
            layout.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            graphics
                .device
                .CreateTexture2D(&layout, None, Some(&mut staging))?;
        }
        Ok(Self {
            small,
            staging: staging.unwrap(),
            pending: false,
        })
    }

    pub fn capture(&mut self, graphics: &Graphics, frame: &Direct3D11CaptureFrame) -> Result<()> {
        if self.pending {
            return Ok(());
        }
        self.small.convert(frame, 0)?;
        // SAFETY: Both resources belong to this device and have matching layouts.
        unsafe {
            graphics
                .context
                .CopyResource(&self.staging, &self.small.ring[0])
        };
        self.pending = true;
        Ok(())
    }

    pub fn poll(&mut self, graphics: &Graphics) -> Option<Vec<u8>> {
        self.read(graphics, D3D11_MAP_FLAG_DO_NOT_WAIT.0 as u32)
    }

    /// Only for the idle viewer's private D3D device. The map submits its
    /// commands and returns the current image rather than waiting one UI tick.
    pub fn standby_frame(&mut self, graphics: &Graphics) -> Option<Vec<u8>> {
        self.read(graphics, 0)
    }

    fn read(&mut self, graphics: &Graphics, flags: u32) -> Option<Vec<u8>> {
        if !self.pending {
            return None;
        }
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        let (w, h) = self.small.size;
        let row = w as usize;
        let rows = h as usize + h as usize / 2;
        // SAFETY: NV12 has h luma and h/2 interleaved chroma rows with the
        // same pitch. Only the w useful bytes of each row survive Unmap.
        let pixels = unsafe {
            if graphics
                .context
                .Map(&self.staging, 0, D3D11_MAP_READ, flags, Some(&mut map))
                .is_err()
            {
                return None;
            }
            let mut pixels = Vec::with_capacity(row * rows);
            let pitch = map.RowPitch as usize;
            let start = map.pData.cast::<u8>();
            if pitch == row {
                pixels.extend_from_slice(std::slice::from_raw_parts(start, row * rows));
            } else {
                for y in 0..rows {
                    pixels.extend_from_slice(std::slice::from_raw_parts(start.add(y * pitch), row));
                }
            }
            graphics.context.Unmap(&self.staging, 0);
            pixels
        };
        self.pending = false;
        Some(pixels)
    }
}

fn area(left: u32, top: u32, right: u32, bottom: u32) -> RECT {
    RECT {
        left: left as i32,
        top: top as i32,
        right: right as i32,
        bottom: bottom as i32,
    }
}

#[test]
fn cropped_picture_preserves_monitor_offsets_and_scaling() {
    let crop = Crop(Some((area(144, 0, 3840, 2160), (3840, 2160))));
    let (from, size) = crop.region(1920, 1080);
    assert_eq!((from.left, from.top), (72, 0));
    assert_eq!(size, (1848, 1080));
    let crop = Crop(Some((area(0, 0, 3840, 2016), (3840, 2160))));
    assert_eq!(crop.region(3840, 2160).1, (3840, 2016));
    assert_eq!(Crop::default().region(3840, 2160).1, (3840, 2160));
}

/// Moves an area from the shown size to the stored one.
fn stretch(part: RECT, shown: (u32, u32), size: (u32, u32)) -> RECT {
    let across = |side: i32| (side as u32 * size.0 + shown.0 / 2) / shown.0;
    let down = |side: i32| (side as u32 * size.1 + shown.1 / 2) / shown.1;
    area(
        across(part.left),
        down(part.top),
        across(part.right),
        down(part.bottom),
    )
}

/// The greatest centred area with the shape of the source.
fn fit(source: (u32, u32), size: (u32, u32)) -> RECT {
    let scale =
        (f64::from(size.0) / f64::from(source.0)).min(f64::from(size.1) / f64::from(source.1));
    let even = |side: u32, most: u32| {
        let side = (f64::from(side) * scale).round() as u32;
        // One missing line is not worth a black border.
        if side + 2 >= most {
            most
        } else {
            side.max(2) & !1
        }
    };
    let (width, height) = (even(source.0, size.0), even(source.1, size.1));
    let (left, top) = ((size.0 - width) / 4 * 2, (size.1 - height) / 4 * 2);
    area(left, top, left + width, top + height)
}

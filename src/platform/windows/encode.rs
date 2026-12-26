//! The video encoder of the graphics card.

use std::{
    sync::{OnceLock, mpsc::Sender},
    thread,
};

use windows::{
    Win32::{
        Foundation::LUID,
        Graphics::Direct3D11::ID3D11Texture2D,
        Media::MediaFoundation::*,
        System::{
            Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree},
            Variant::VARIANT,
        },
    },
    core::{GUID, Interface, Result},
};

use super::{Carry, screen::Graphics, video::Order};
use crate::{nal::Codec, timeline::SECOND};

pub struct Encoder {
    activate: IMFActivate,
    transform: IMFTransform,
    buffers: Vec<IMFMediaBuffer>,
    rate: i64,
    begun: bool,
}

pub struct Picture {
    pub slot: i64,
    pub key: bool,
    pub data: Vec<u8>,
}

pub struct Plan {
    pub codec: Codec,
    pub size: (u32, u32),
    pub rate: u32,
    pub bits: u32,
}

/// Points per second from which on the encoder has to favour speed. A little
/// more than 4K with 60 pictures.
const BUSY: u64 = 3840 * 2160 * 70;

fn pair(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

fn format_of(codec: Codec) -> (GUID, &'static str) {
    match codec {
        Codec::H264 => (MFVideoFormat_H264, "H.264"),
        Codec::Hevc => (MFVideoFormat_HEVC, "HEVC"),
        Codec::Av1 => (MFVideoFormat_AV1, "AV1"),
    }
}

/// The formats that a graphics card in this computer can encode.
pub fn codecs() -> &'static [Codec] {
    static KNOWN: OnceLock<Vec<Codec>> = OnceLock::new();
    KNOWN.get_or_init(|| {
        // SAFETY: Prepares this thread and may be repeated.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let all = [Codec::H264, Codec::Hevc, Codec::Av1];
        let known =
            |codec: &Codec| find(None, format_of(*codec).0).is_ok_and(|list| !list.is_empty());
        all.into_iter().filter(known).collect()
    })
}

/// Asks for encoders, either on one card or on all of them.
fn find(card: Option<LUID>, format: GUID) -> Result<Vec<IMFActivate>> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: format,
    };
    // SAFETY: The list belongs to us after the call. Every entry is taken out
    // once and the memory is freed as documented.
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes: IMFAttributes = attributes.expect("the call has succeeded");
        if let Some(card) = card {
            let mut name = [0; 8];
            name[..4].copy_from_slice(&card.LowPart.to_ne_bytes());
            name[4..].copy_from_slice(&card.HighPart.to_ne_bytes());
            attributes.SetBlob(&MFT_ENUM_ADAPTER_LUID, &name)?;
        }
        let (mut list, mut count) = (std::ptr::null_mut(), 0);
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &attributes,
            &mut list,
            &mut count,
        )?;
        let mut found = Vec::new();
        for index in 0..count as usize {
            found.extend(list.add(index).read());
        }
        CoTaskMemFree(Some(list.cast()));
        Ok(found)
    }
}

impl Encoder {
    pub fn new(
        graphics: &Graphics,
        ring: &[ID3D11Texture2D],
        plan: &Plan,
        orders: Sender<Order>,
    ) -> std::result::Result<Self, String> {
        let (format, name) = format_of(plan.codec);
        let mut reason = format!("The graphics card offers no {name} encoder");
        for activate in find(Some(graphics.card), format).unwrap_or_default() {
            match Self::open(graphics, ring, plan, format, activate) {
                Ok(encoder) => {
                    encoder.listen(orders).map_err(super::explain(name))?;
                    return Ok(encoder);
                }
                Err(error) => {
                    let what = format!("The {name} encoder refuses this format");
                    reason = super::explain(&what)(error);
                }
            }
        }
        Err(reason)
    }

    fn open(
        graphics: &Graphics,
        ring: &[ID3D11Texture2D],
        plan: &Plan,
        format: GUID,
        activate: IMFActivate,
    ) -> Result<Self> {
        // SAFETY: The order of these calls is the one from the documentation
        // of asynchronous encoders. All results are checked.
        unsafe {
            let transform: IMFTransform = activate.ActivateObject()?;
            let attributes = transform.GetAttributes()?;
            attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;

            let (mut token, mut manager) = (0, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
            let manager = manager.expect("the call has succeeded");
            manager.ResetDevice(&graphics.device, token)?;
            let raw = manager.as_raw() as usize;
            transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, raw)?;

            let set = |api: &GUID, value: VARIANT| {
                // An encoder that lacks one of these still works.
                if let Ok(api_object) = transform.cast::<ICodecAPI>() {
                    let _ = api_object.SetValue(api, &value);
                }
            };
            set(
                &CODECAPI_AVEncCommonRateControlMode,
                VARIANT::from(eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32),
            );
            set(&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(plan.bits));
            let most = plan.bits / 2 * 3;
            set(&CODECAPI_AVEncCommonMaxBitRate, VARIANT::from(most));
            set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(plan.rate * 2));
            set(&CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));

            let (width, height) = plan.size;
            if u64::from(width) * u64::from(height) * u64::from(plan.rate) > BUSY {
                set(&CODECAPI_AVEncCommonQualityVsSpeed, VARIANT::from(0u32));
            }

            let output = Self::format(plan, format)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, plan.bits)?;
            let profile = match plan.codec {
                Codec::H264 => eAVEncH264VProfile_High.0,
                Codec::Hevc => eAVEncH265VProfile_Main_420_8.0,
                Codec::Av1 => eAVEncAV1VProfile_Main_420_8.0,
            };
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, profile as u32)?;
            transform.SetOutputType(0, &output, 0)?;
            transform.SetInputType(0, &Self::format(plan, MFVideoFormat_NV12)?, 0)?;

            let mut buffers = Vec::new();
            for texture in ring {
                let iid = &ID3D11Texture2D::IID;
                let buffer = MFCreateDXGISurfaceBuffer(iid, texture, 0, false)?;
                let length = buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?;
                buffer.SetCurrentLength(length)?;
                buffers.push(buffer);
            }
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                activate,
                transform,
                buffers,
                rate: plan.rate.into(),
                begun: false,
            })
        }
    }

    fn format(plan: &Plan, format: GUID) -> Result<IMFMediaType> {
        // SAFETY: The calls only fill a list of values.
        unsafe {
            let kind = MFCreateMediaType()?;
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            kind.SetGUID(&MF_MT_SUBTYPE, &format)?;
            kind.SetUINT64(&MF_MT_FRAME_SIZE, pair(plan.size.0, plan.size.1))?;
            kind.SetUINT64(&MF_MT_FRAME_RATE, pair(plan.rate, 1))?;
            kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
            let interlace = MFVideoInterlace_Progressive.0 as u32;
            kind.SetUINT32(&MF_MT_INTERLACE_MODE, interlace)?;
            let range = MFNominalRange_16_235.0 as u32;
            kind.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, range)?;
            let primaries = MFVideoPrimaries_BT709.0 as u32;
            kind.SetUINT32(&MF_MT_VIDEO_PRIMARIES, primaries)?;
            let curve = MFVideoTransFunc_709.0 as u32;
            kind.SetUINT32(&MF_MT_TRANSFER_FUNCTION, curve)?;
            let matrix = MFVideoTransferMatrix_BT709.0 as u32;
            kind.SetUINT32(&MF_MT_YUV_MATRIX, matrix)?;
            Ok(kind)
        }
    }

    /// Passes on what the encoder wants. Ends when the encoder is closed.
    fn listen(&self, orders: Sender<Order>) -> Result<()> {
        let events = Carry(self.transform.cast::<IMFMediaEventGenerator>()?);
        let listen = move || {
            let events = events.open();
            // SAFETY: The call waits and returns an error after the shutdown.
            while let Ok(event) = unsafe { events.GetEvent(Default::default()) } {
                // SAFETY: Both calls only read values.
                let (kind, status) = unsafe {
                    (
                        event.GetType().unwrap_or_default(),
                        event.GetStatus().unwrap_or_default(),
                    )
                };
                #[allow(non_upper_case_globals)]
                let order = match MF_EVENT_TYPE(kind as i32) {
                    _ if status.is_err() => Order::Broken(status.into()),
                    METransformNeedInput => Order::Need,
                    METransformHaveOutput => Order::Output,
                    METransformDrainComplete => Order::Drained,
                    _ => continue,
                };
                if orders.send(order).is_err() {
                    return;
                }
            }
        };
        let _ = thread::Builder::new().name("encoder".into()).spawn(listen);
        Ok(())
    }

    pub fn input(&self, place: usize, slot: i64) -> Result<()> {
        // SAFETY: The picture in this place stays unchanged until the encoder
        // has delivered this slot.
        unsafe {
            let sample = MFCreateSample()?;
            sample.AddBuffer(&self.buffers[place])?;
            sample.SetSampleTime(slot * SECOND / self.rate)?;
            sample.SetSampleDuration(SECOND / self.rate)?;
            self.transform.ProcessInput(0, &sample, 0)
        }
    }

    pub fn output(&mut self) -> Result<Option<Picture>> {
        // SAFETY: The encoder brings its own memory. The sample is taken out of
        // the structure once, and the data is copied while it is locked.
        unsafe {
            let mut buffers = [MFT_OUTPUT_DATA_BUFFER::default()];
            let mut status = 0;
            let result = self.transform.ProcessOutput(0, &mut buffers, &mut status);
            let sample = std::mem::ManuallyDrop::take(&mut buffers[0].pSample);
            drop(std::mem::ManuallyDrop::take(&mut buffers[0].pEvents));
            if let Err(error) = result {
                if error.code() == MF_E_TRANSFORM_STREAM_CHANGE {
                    let kind = self.transform.GetOutputAvailableType(0, 0)?;
                    self.transform.SetOutputType(0, &kind, 0)?;
                    return Ok(None);
                }
                return Err(error);
            }
            let Some(sample) = sample else {
                return Ok(None);
            };
            let time = sample.GetSampleTime()?;
            let slot = (time * self.rate + SECOND / 2).div_euclid(SECOND);
            let key = sample
                .GetUINT32(&MFSampleExtension_CleanPoint)
                .is_ok_and(|key| key != 0);
            let mut data = Vec::new();
            if !std::mem::replace(&mut self.begun, true) {
                // Some encoders keep the parameter sets out of the stream.
                let kind = self.transform.GetOutputCurrentType(0)?;
                let size = kind.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).unwrap_or(0);
                data.resize(size as usize, 0);
                if size > 0 {
                    kind.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut data, None)?;
                }
            }
            copy(&sample, &mut data)?;
            Ok(Some(Picture { slot, key, data }))
        }
    }

    /// Asks for everything that is still inside.
    pub fn drain(&self) -> Result<()> {
        // SAFETY: Plain messages without parameters.
        unsafe {
            self.transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)?;
            self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
        }
    }
}

/// Adds the content of a sample to the data.
pub unsafe fn copy(sample: &IMFSample, data: &mut Vec<u8>) -> Result<()> {
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut start, mut length) = (std::ptr::null_mut(), 0);
        buffer.Lock(&mut start, None, Some(&mut length))?;
        data.extend_from_slice(std::slice::from_raw_parts(start, length as usize));
        buffer.Unlock()
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: Ends the encoder and with it the thread that listens to it.
        unsafe {
            if let Ok(object) = self.transform.cast::<IMFShutdown>() {
                let _ = object.Shutdown();
            }
            let _ = self.activate.ShutdownObject();
        }
    }
}

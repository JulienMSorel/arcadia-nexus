//! Speed of H.264 encoding with Media Foundation: the graphics card's
//! encoder and Windows' software one.
//!
//! Every picture is timed from the captured picture on the graphics card
//! to finished H.264 bytes, so colour conversion is included in both, and
//! the way to memory in the software one.

use std::collections::HashMap;
use std::mem::ManuallyDrop;
use std::time::{Duration, Instant};

use windows::core::{Interface, Result, GUID, PWSTR};
use windows::Win32::Foundation::{E_FAIL, E_NOTIMPL};
use windows::Win32::Graphics::Direct3D11::{
    ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice, ID3D11VideoProcessor,
    ID3D11VideoProcessorEnumerator, D3D11_BOX, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_STREAM,
    D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D,
    D3D11_VPOV_DIMENSION_TEXTURE2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_RATIONAL,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Variant::VARIANT;

use super::capture::Screen;
use super::code;
use crate::facts::Facts;
use crate::report::times;

const PICTURES: usize = 150;
/// Longer than this and the encoder is stopped with what it has done.
const LONGEST: Duration = Duration::from_secs(8);
const RATE: u32 = 60;
/// Pixels the picture moves up each time.
const SCROLL: usize = 8;

/// Measures both encoders with `picture` and writes `hw.*` and `sw.*`.
pub fn measure(screen: &Screen, picture: &ID3D11Texture2D, size: (u32, u32), facts: &mut Facts) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) {
            facts.set("hw.error", code(&e));
            facts.set("sw.error", code(&e));
            return;
        }
        // H.264 colour needs even sizes.
        let size = (size.0 & !1, size.1 & !1);
        match Scroller::new(screen, picture, size) {
            Ok(mut scroller) => {
                hardware(&mut scroller, facts);
                software(&mut scroller, facts);
            }
            Err(e) => {
                facts.set("hw.error", code(&e));
                facts.set("sw.error", code(&e));
            }
        }
        let _ = MFShutdown();
    }
}

fn store(facts: &mut Facts, key: &str, name: &str, low_latency: bool, run: Result<Watch>) {
    facts.set(&format!("{key}.name"), name);
    facts.answer(&format!("{key}.low_latency"), low_latency);
    let run = run.map(|watch| {
        if !watch.ms.is_empty() {
            let size = watch.bytes as f64 / 1024.0 / watch.ms.len() as f64;
            facts.set(&format!("{key}.size"), format!("{size:.0}"));
        }
        times(&watch.ms)
    });
    match run {
        Ok(Some((average, worst, first))) => {
            facts.set(&format!("{key}.average"), format!("{average:.2}"));
            facts.set(&format!("{key}.worst"), format!("{worst:.2}"));
            facts.set(&format!("{key}.first"), format!("{first:.2}"));
        }
        Ok(None) => facts.set(&format!("{key}.error"), "no output"),
        Err(e) => facts.set(&format!("{key}.error"), code(&e)),
    }
}

// ------------------------------------------------------------- pictures

/// Makes the pictures to encode: the captured one, scrolling, in NV12.
struct Scroller<'a> {
    screen: &'a Screen,
    source: &'a ID3D11Texture2D,
    width: u32,
    height: u32,
    /// The scrolled picture, still BGRA.
    scrolled: ID3D11Texture2D,
    /// Several, because an encoder may still read the one before.
    converted: Vec<ID3D11Texture2D>,
    readable: ID3D11Texture2D,
    video: ID3D11VideoDevice,
    context: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
}

impl<'a> Scroller<'a> {
    unsafe fn new(
        screen: &'a Screen,
        source: &'a ID3D11Texture2D,
        (width, height): (u32, u32),
    ) -> Result<Scroller<'a>> {
        let video: ID3D11VideoDevice = screen.device.cast()?;
        let rate = DXGI_RATIONAL {
            Numerator: RATE,
            Denominator: 1,
        };
        let enumerator =
            video.CreateVideoProcessorEnumerator(&D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: width,
                InputHeight: height,
                OutputFrameRate: rate,
                OutputWidth: width,
                OutputHeight: height,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            })?;
        let processor = video.CreateVideoProcessor(&enumerator, 0)?;
        Ok(Scroller {
            screen,
            source,
            width,
            height,
            scrolled: screen.texture(width, height, DXGI_FORMAT_B8G8R8A8_UNORM, false)?,
            converted: (0..4)
                .map(|_| screen.texture(width, height, DXGI_FORMAT_NV12, false))
                .collect::<Result<_>>()?,
            readable: screen.texture(width, height, DXGI_FORMAT_NV12, true)?,
            context: screen.context.cast()?,
            video,
            enumerator,
            processor,
        })
    }

    /// Picture number `n`, on the graphics card.
    unsafe fn picture(&self, n: usize) -> Result<&ID3D11Texture2D> {
        let moved = (n * SCROLL % self.height as usize) as u32;
        let copy = |from: u32, to: u32, rows: u32| {
            let part = D3D11_BOX {
                left: 0,
                top: from,
                front: 0,
                right: self.width,
                bottom: from + rows,
                back: 1,
            };
            self.screen.context.CopySubresourceRegion(
                &self.scrolled,
                0,
                0,
                to,
                0,
                self.source,
                0,
                Some(&part),
            );
        };
        copy(moved, 0, self.height - moved);
        if moved > 0 {
            copy(0, self.height - moved, moved);
        }

        let output = &self.converted[n % self.converted.len()];
        let mut to = None;
        self.video.CreateVideoProcessorOutputView(
            output,
            &self.enumerator,
            &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                ..Default::default()
            },
            Some(&mut to),
        )?;
        let mut from = None;
        self.video.CreateVideoProcessorInputView(
            &self.scrolled,
            &self.enumerator,
            &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                ..Default::default()
            },
            Some(&mut from),
        )?;
        let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
            Enable: true.into(),
            pInputSurface: ManuallyDrop::new(from),
            ..Default::default()
        };
        let done = self.context.VideoProcessorBlt(
            &self.processor,
            to.as_ref(),
            0,
            std::slice::from_ref(&stream),
        );
        ManuallyDrop::drop(&mut stream.pInputSurface);
        done?;
        Ok(output)
    }

    /// Picture number `n` as a sample on the graphics card.
    unsafe fn on_card(&self, n: usize) -> Result<IMFSample> {
        let texture = self.picture(n)?;
        let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, texture, 0, false)?;
        // Hardware encoders look at the length of the buffer.
        buffer.SetCurrentLength(buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?)?;
        self.screen.context.Flush();
        sample(&buffer, n)
    }

    /// Picture number `n` as a sample in memory.
    unsafe fn in_memory(&self, n: usize) -> Result<IMFSample> {
        let texture = self.picture(n)?;
        self.screen.context.CopyResource(&self.readable, texture);
        let (width, height) = (self.width as usize, self.height as usize);
        // Brightness, then colour at half the rows.
        let rows = height + height / 2;
        let buffer = MFCreateMemoryBuffer((width * rows) as u32)?;
        let mut to = std::ptr::null_mut();
        buffer.Lock(&mut to, None, None)?;
        let copied = self.screen.read(&self.readable, rows, |bytes, pitch| {
            for row in 0..rows {
                std::ptr::copy_nonoverlapping(
                    bytes[row * pitch..][..width].as_ptr(),
                    to.add(row * width),
                    width,
                );
            }
        });
        buffer.Unlock()?;
        copied?;
        buffer.SetCurrentLength((width * rows) as u32)?;
        sample(&buffer, n)
    }
}

/// Length of a picture in Media Foundation's unit (100 ns).
const LENGTH: i64 = 10_000_000 / RATE as i64;

unsafe fn sample(buffer: &IMFMediaBuffer, n: usize) -> Result<IMFSample> {
    let sample = MFCreateSample()?;
    sample.AddBuffer(buffer)?;
    sample.SetSampleTime(n as i64 * LENGTH)?;
    sample.SetSampleDuration(LENGTH)?;
    Ok(sample)
}

// ------------------------------------------------------------- encoders

unsafe fn set_types(encoder: &IMFTransform, width: u32, height: u32) -> Result<()> {
    let pair = |a: u32, b: u32| (u64::from(a) << 32) | u64::from(b);
    let common = |subtype: &GUID| -> Result<IMFMediaType> {
        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        kind.SetUINT64(&MF_MT_FRAME_SIZE, pair(width, height))?;
        kind.SetUINT64(&MF_MT_FRAME_RATE, pair(RATE, 1))?;
        kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        Ok(kind)
    };
    let output = common(&MFVideoFormat_H264)?;
    // About 0.1 bit per pixel: a sharp desktop at 60 pictures per second.
    let bits = u64::from(width) * u64::from(height) * u64::from(RATE) / 10;
    output.SetUINT32(&MF_MT_AVG_BITRATE, bits.min(80_000_000) as u32)?;
    output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_Main.0 as u32)?;
    encoder.SetOutputType(0, &output, 0)?;
    encoder.SetInputType(0, &common(&MFVideoFormat_NV12)?, 0)
}

/// Asks for low latency; says whether the encoder took it.
unsafe fn low_latency(encoder: &IMFTransform) -> bool {
    encoder
        .cast::<ICodecAPI>()
        .and_then(|c| c.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true)))
        .is_ok()
}

/// Takes one finished picture; gives its number and its bytes. `None`: not yet.
unsafe fn take(encoder: &IMFTransform) -> Result<Option<(usize, u32)>> {
    let info = encoder.GetOutputStreamInfo(0)?;
    let own = MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0;
    let sample = if info.dwFlags & own as u32 == 0 {
        let sample = MFCreateSample()?;
        sample.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(1 << 20))?)?;
        Some(sample)
    } else {
        None
    };
    let mut output = [MFT_OUTPUT_DATA_BUFFER {
        pSample: ManuallyDrop::new(sample),
        ..Default::default()
    }];
    let mut status = 0;
    let result = encoder.ProcessOutput(0, &mut output, &mut status);
    let sample = ManuallyDrop::take(&mut output[0].pSample);
    drop(ManuallyDrop::take(&mut output[0].pEvents));
    match result {
        Ok(()) => {
            let sample = sample.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
            let number = (sample.GetSampleTime()? + LENGTH / 2) / LENGTH;
            Ok(Some((number.max(0) as usize, sample.GetTotalLength()?)))
        }
        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(None),
        Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
            encoder.SetOutputType(0, &encoder.GetOutputAvailableType(0, 0)?, 0)?;
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// When each picture went in, and how long each took.
#[derive(Default)]
struct Watch {
    started: HashMap<usize, Instant>,
    ms: Vec<f64>,
    bytes: u64,
}

impl Watch {
    fn start(&mut self, n: usize) {
        self.started.insert(n, Instant::now());
    }

    fn finish(&mut self, n: usize, bytes: u32) {
        self.bytes += u64::from(bytes);
        if let Some(at) = self.started.remove(&n) {
            self.ms.push(at.elapsed().as_secs_f64() * 1000.0);
        }
    }
}

unsafe fn hardware(scroller: &mut Scroller, facts: &mut Facts) {
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0;
    if let Err(e) = MFTEnumEx(
        MFT_CATEGORY_VIDEO_ENCODER,
        MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
        None,
        Some(&output),
        &mut list,
        &mut count,
    ) {
        facts.set("hw.error", code(&e));
        return;
    }
    let found: Vec<IMFActivate> = (0..count as usize)
        .filter_map(|i| std::ptr::read(list.add(i)))
        .collect();
    CoTaskMemFree(Some(list.cast()));

    // Several graphics cards: the first encoder that works with the one
    // the screen is on.
    let mut failures: Vec<(String, bool, windows::core::Error)> = Vec::new();
    let mut others = Vec::new();
    let mut working = false;
    for activate in &found {
        let name = friendly_name(activate);
        if working {
            others.push(name);
            continue;
        }
        let mut accepted = false;
        match hardware_run(scroller, activate, &mut accepted) {
            Ok(watch) => {
                store(facts, "hw", &name, accepted, Ok(watch));
                working = true;
            }
            Err(e) => failures.push((name, accepted, e)),
        }
        let _ = activate.ShutdownObject();
    }
    if !working && !failures.is_empty() {
        let (name, accepted, e) = failures.remove(0);
        store(facts, "hw", &name, accepted, Err(e));
    }
    others.extend(
        failures
            .iter()
            .map(|(name, _, e)| format!("{name} ({})", code(e))),
    );
    if !others.is_empty() {
        facts.set("hw.others", others.join(", "));
    }
}

unsafe fn friendly_name(activate: &IMFActivate) -> String {
    let mut text = PWSTR::null();
    let mut length = 0;
    if activate
        .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut text, &mut length)
        .is_err()
    {
        return "?".into();
    }
    let name = text.to_string().unwrap_or("?".into());
    CoTaskMemFree(Some(text.0.cast()));
    name
}

/// Hardware encoders work on their own threads and say by events when
/// they want a picture and when one is ready.
unsafe fn hardware_run(
    scroller: &Scroller,
    activate: &IMFActivate,
    accepted: &mut bool,
) -> Result<Watch> {
    let encoder: IMFTransform = activate.ActivateObject()?;
    let attributes = encoder.GetAttributes()?;
    attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
    if attributes.GetUINT32(&MF_SA_D3D11_AWARE).unwrap_or(0) == 0 {
        return Err(E_NOTIMPL.into());
    }
    let mut token = 0;
    let mut manager = None;
    MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
    let manager = manager.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
    manager.ResetDevice(&scroller.screen.device, token)?;
    encoder.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
    *accepted = low_latency(&encoder);
    set_types(&encoder, scroller.width, scroller.height)?;
    if !*accepted {
        // Some encoders only take it once they know the format.
        *accepted = low_latency(&encoder);
    }
    let events: IMFMediaEventGenerator = encoder.cast()?;
    encoder.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
    encoder.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;

    let begin = Instant::now();
    let mut watch = Watch::default();
    let mut wanted = 0usize;
    let mut next = 0usize;
    let mut last = Instant::now();
    while watch.ms.len() < PICTURES && begin.elapsed() < LONGEST {
        match events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
            Ok(event) => {
                event.GetStatus()?.ok()?;
                let kind = event.GetType()? as i32;
                if kind == METransformNeedInput.0 {
                    wanted += 1;
                } else if kind == METransformHaveOutput.0 {
                    if let Some((n, bytes)) = take(&encoder)? {
                        watch.finish(n, bytes);
                    }
                }
            }
            Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => std::thread::yield_now(),
            Err(e) => return Err(e),
        }
        // One at a time; more only when the encoder waits for more before
        // it gives anything back.
        let stuck = last.elapsed() > Duration::from_millis(100);
        if wanted > 0 && next < PICTURES && (watch.started.is_empty() || stuck) {
            wanted -= 1;
            last = Instant::now();
            watch.start(next);
            encoder.ProcessInput(0, &scroller.on_card(next)?, 0)?;
            next += 1;
        }
    }
    let _ = encoder.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
    let _ = encoder.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
    let _ = encoder.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, 0);
    Ok(watch)
}

unsafe fn software(scroller: &mut Scroller, facts: &mut Facts) {
    let mut accepted = false;
    let run = software_run(scroller, &mut accepted);
    store(facts, "sw", "H264 Encoder MFT", accepted, run);
}

unsafe fn software_run(scroller: &Scroller, accepted: &mut bool) -> Result<Watch> {
    let encoder: IMFTransform =
        CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER)?;
    *accepted = low_latency(&encoder);
    set_types(&encoder, scroller.width, scroller.height)?;
    encoder.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
    encoder.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
    let begin = Instant::now();
    let mut watch = Watch::default();
    for n in 0..PICTURES {
        if begin.elapsed() > LONGEST {
            break;
        }
        watch.start(n);
        encoder.ProcessInput(0, &scroller.in_memory(n)?, 0)?;
        while let Some((done, bytes)) = take(&encoder)? {
            watch.finish(done, bytes);
        }
    }
    Ok(watch)
}

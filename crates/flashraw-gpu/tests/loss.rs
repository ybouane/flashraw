//! Device loss, hung devices, software adapters and bounded submissions.
//!
//! Everything here runs on whatever adapter there is, a software one included, and small
//! frames keep it fast: losses are real (`Device::destroy`), hangs are injected so that the
//! timeout does not have to be waited out at its default length.

#[path = "../../flashraw/tests/common/fixtures.rs"]
mod fixtures;

#[path = "../../flashraw/tests/common/synthetic.rs"]
mod synthetic;

use flashraw::{Backend, DecodeOptions, Demosaic, Error, FlashRaw, OutputFormat};
use flashraw_core::{CfaPattern, FrameInfo, Rect};
use flashraw_gpu::{AdapterClass, DevelopOutput, DevelopSpec, Fault, GpuContext, GpuFrame, GpuOp};
use std::sync::Arc;

const W: u32 = 1024;
const H: u32 = 768;

fn context() -> Option<Arc<GpuContext>> {
    match flashraw_gpu::block_on(GpuContext::new()) {
        Ok(c) => Some(Arc::new(c)),
        Err(e) => {
            fixtures::skip("gpu loss", &format!("no GPU adapter: {e}"));
            None
        }
    }
}

fn mosaic() -> Vec<u16> {
    (0..W * H).map(|i| ((i.wrapping_mul(2_654_435_761) >> 11) % 4000) as u16).collect()
}

fn info() -> FrameInfo {
    let mut info = FrameInfo::new(W, H, 12);
    info.cfa = Some(CfaPattern::RGGB);
    info
}

fn develop() -> GpuOp<'static> {
    GpuOp::Develop(DevelopSpec {
        crop: Rect::full(W, H),
        neutral_highlights: false,
        half_size: false,
        wb: [2.0, 1.0, 1.5, 1.0],
        cam_to_rgb: [[1.6, -0.4, -0.2], [-0.2, 1.4, -0.2], [0.0, -0.5, 1.5]],
        curve: None,
        tone: None,
        orientation: Default::default(),
        output: DevelopOutput::Rgba8,
        levels: None,
        edge: None,
        recon: None,
    })
}

fn run(ctx: &Arc<GpuContext>, data: &[u16]) -> flashraw_core::Result<flashraw_gpu::GpuRun> {
    ctx.run_blocking(&GpuFrame::from_u16(data, W, H, 1), &info(), &develop())
}

fn lost(e: &Error) -> bool {
    matches!(e, Error::GpuDeviceLost(_)) && e.kind() == "GpuDeviceLost"
}

/// A device that goes away in the middle of a run, before it and after it: typed errors,
/// no panic, no wait.
#[test]
fn a_lost_device_is_a_typed_error_everywhere() {
    let Some(ctx) = context() else { return };
    let data = mosaic();
    let ok = run(&ctx, &data).unwrap();

    // Small tiles, so that the loss happens between two of them.
    ctx.set_submission_target_ms(1);
    ctx.override_limits(Some(256 << 10), None);
    ctx.inject_fault(Fault::LoseAfterSubmissions(2));
    let t = std::time::Instant::now();
    let e = run(&ctx, &data).unwrap_err();
    assert!(lost(&e), "{e}");
    assert!(t.elapsed().as_secs() < 10, "took {:?}", t.elapsed());
    assert!(ctx.lost_reason().is_some());

    // Later work fails at once, and so does reading back a result made before the loss.
    let e = run(&ctx, &data).unwrap_err();
    assert!(lost(&e), "{e}");
    let e = ok.image.download().unwrap_err();
    assert!(lost(&e), "{e}");
    let e = flashraw_gpu::block_on(ctx.wait_idle()).unwrap_err();
    assert!(lost(&e), "{e}");
}

/// A destroyed device reports itself through wgpu's device-lost callback.
#[test]
fn destroying_the_device_marks_the_context() {
    let Some(ctx) = context() else { return };
    ctx.device().destroy();
    let e = run(&ctx, &mosaic()).unwrap_err();
    assert!(lost(&e) || matches!(e, Error::GpuUnavailable(_)), "{e}");
    assert!(ctx.lost_reason().is_some(), "the device-lost callback did not run");
}

/// Work that never completes ends after the stall timeout, not never.
#[test]
fn a_hung_device_is_given_up_after_the_timeout() {
    let Some(ctx) = context() else { return };
    let data = mosaic();
    run(&ctx, &data).unwrap();
    ctx.set_stall_timeout_ms(300);
    ctx.inject_fault(Fault::Stall);
    let t = std::time::Instant::now();
    let e = run(&ctx, &data).unwrap_err();
    assert!(lost(&e), "{e}");
    assert!(e.to_string().contains("no progress"), "{e}");
    assert!(t.elapsed().as_secs_f64() < 5.0, "took {:?}", t.elapsed());
}

/// A slow device gets more, smaller submissions, and the same pixels.
#[test]
fn small_submissions_give_the_same_image() {
    let Some(ctx) = context() else { return };
    let data = mosaic();
    let whole = run(&ctx, &data).unwrap();
    assert_eq!(whole.timings.bands, 1, "a 0.8 MP frame is one submission by default");
    let (want, _) = whole.image.download().unwrap();

    ctx.set_submission_target_ms(1);
    // Stand for a slow adapter: with nothing measured yet, a fresh context plans from the
    // class default, which the tiny target turns into short tiles.
    let Some(slow) = context() else { return };
    slow.set_submission_target_ms(1);
    slow.override_limits(Some(512 << 10), None);
    let before = slow.submissions();
    let tiled = run(&slow, &data).unwrap();
    assert!(tiled.timings.bands > 4, "{} bands", tiled.timings.bands);
    assert!(slow.submissions() - before >= tiled.timings.bands as u64);
    let (got, _) = tiled.image.download().unwrap();
    assert!(got == want, "tiling changed the image");
}

/// Cancelling stops between tiles.
#[test]
fn a_cancelled_token_stops_between_submissions() {
    let Some(ctx) = context() else { return };
    ctx.set_submission_target_ms(1);
    ctx.override_limits(Some(256 << 10), None);
    let token = flashraw_core::CancelToken::new();
    token.cancel();
    let _scope = flashraw_core::cancel::enter(Some(token));
    let e = run(&ctx, &mosaic()).unwrap_err();
    assert!(e.is_cancelled(), "{e}");
}

/// Held by the tests that use the process-wide context.
static GLOBAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn opts(backend: Backend, output: OutputFormat) -> DecodeOptions {
    DecodeOptions { backend, ..DecodeOptions::new(output) }
}

/// A context whose adapter claims to be a graphics card, whatever it really is, so that the
/// paths behind the software-adapter refusal run too. The device belongs to the "application".
fn pretend_hardware() -> Option<Arc<GpuContext>> {
    use flashraw_gpu::wgpu;
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
    let adapter = flashraw_gpu::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
    let (device, queue) = flashraw_gpu::block_on(
        adapter.request_device(&wgpu::DeviceDescriptor { required_limits: adapter.limits(), ..Default::default() }),
    )
    .ok()?;
    let mut info = adapter.get_info();
    info.name = "test adapter".into();
    info.driver.clear();
    info.driver_info.clear();
    info.device_type = wgpu::DeviceType::DiscreteGpu;
    Some(Arc::new(GpuContext::from_device(device, queue, &info)))
}

fn photo() -> Vec<u8> {
    synthetic::dng(640, 480, 2, &[0, 1, 1, 2], 4.0)
}

/// The asynchronous path (the browser's) keeps the settings the GPU cannot develop: it does
/// them on the CPU instead of leaving them out.
#[test]
fn the_asynchronous_path_never_drops_settings() {
    let _global = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    let Some(hardware) = pretend_hardware() else {
        fixtures::skip("gpu loss", "no GPU adapter");
        return;
    };
    flashraw::gpu::set_context(hardware);
    let bytes = photo();
    let raw = FlashRaw::open(bytes.as_slice()).unwrap();
    let base = opts(Backend::Gpu, OutputFormat::Rgb16);
    for o in [
        DecodeOptions { highlights: flashraw::Highlights::Blend, exposure: 2.0, ..base.clone() },
        DecodeOptions { demosaic: Demosaic::Ppg, ..base.clone() },
        DecodeOptions { white_balance: flashraw::WhiteBalanceMode::Daylight, ..base.clone() },
        DecodeOptions { chromatic_aberration: true, ..base.clone() },
        DecodeOptions {
            noise_reduction: flashraw::NoiseReduction::High,
            demosaic: Demosaic::EdgeAware,
            ..base.clone()
        },
    ] {
        let f = flashraw_gpu::block_on(raw.decode_gpu_async(o.clone())).unwrap();
        assert!(f.stats.backend.gpu_adapter.is_none(), "{o:?} ran on the GPU");
        let cpu = raw.decode(DecodeOptions { backend: Backend::Cpu, ..o.clone() }).unwrap();
        assert!(f.data == cpu.data, "{o:?}");
        // A resident output cannot move to the CPU: an error, not another image.
        let resident = DecodeOptions { output: OutputFormat::GpuRgba8, exposure: 0.0, ..o };
        assert!(flashraw_gpu::block_on(raw.decode_gpu_async(resident)).is_err());
    }
}

/// The rules for software adapters. On a hardware adapter only the validation is checked.
#[test]
fn software_adapters_are_refused_unless_allowed() {
    let _global = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    let bytes = photo();
    let raw = FlashRaw::open(bytes.as_slice()).unwrap();
    for backend in [Backend::Cpu, Backend::CpuSimd, Backend::Auto] {
        let o = DecodeOptions { allow_software_gpu: true, ..opts(backend, OutputFormat::Rgba8) };
        assert_eq!(raw.decode(o).unwrap_err().kind(), "InvalidArgument", "{backend:?}");
    }
    let Some(info) = flashraw_gpu::adapter_info() else {
        fixtures::skip("gpu loss", "no GPU adapter");
        return;
    };
    if info.class != AdapterClass::Software {
        eprintln!("{info} is not a software adapter: nothing is refused here");
        return;
    }
    let cpu = raw.decode(opts(Backend::Cpu, OutputFormat::Rgba8)).unwrap();
    for demosaic in [Demosaic::Ahd, Demosaic::EdgeAware, Demosaic::Bilinear] {
        let o = DecodeOptions { demosaic, ..opts(Backend::Gpu, OutputFormat::Rgba8) };
        let e = raw.decode(o.clone()).unwrap_err();
        assert!(matches!(e, Error::GpuUnavailable(_)) && e.to_string().contains("allow_software_gpu"), "{e}");
        let f = raw.decode(DecodeOptions { allow_software_gpu: true, ..o }).unwrap();
        assert!(f.stats.backend.gpu_adapter.is_some(), "{demosaic:?}");
    }
    // The asynchronous path moves to the CPU for opcode lists; the override must not make that
    // an error.
    let forced = DecodeOptions {
        allow_software_gpu: true,
        output_profile: Some(flashraw::OutputProfile::new(flashraw::ColorSpace::DisplayP3.icc_profile())),
        ..opts(Backend::Gpu, OutputFormat::Rgba8)
    };
    let f = flashraw_gpu::block_on(raw.decode_gpu_async(forced)).unwrap();
    assert!(f.stats.backend.gpu_adapter.is_none());
    // A GPU-resident output cannot move to the CPU.
    let e = raw.decode(opts(Backend::Auto, OutputFormat::GpuRgba8)).unwrap_err();
    assert!(matches!(e, Error::GpuUnavailable(_)), "{e}");
    // `Auto` stays on the CPU and gives the CPU's pixels.
    let auto = raw.decode(opts(Backend::Auto, OutputFormat::Rgba8)).unwrap();
    assert!(auto.stats.backend.gpu_adapter.is_none() && auto.stats.backend.gpu_fallback.is_none());
    assert!(auto.data == cpu.data);
}

/// The asynchronous path (the browser's) retries on the CPU with the same settings when
/// `Backend::Auto`'s GPU run loses the device, and reports the loss when the GPU was forced.
#[test]
fn auto_retries_on_the_cpu_and_forced_gpu_reports_the_loss() {
    let _global = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    let Some(first) = pretend_hardware() else {
        fixtures::skip("gpu loss", "no GPU adapter");
        return;
    };
    assert_eq!(first.info().class, AdapterClass::Discrete);
    let bytes = photo();
    let raw = FlashRaw::open(bytes.as_slice()).unwrap();
    let settings =
        |backend| DecodeOptions { demosaic: Demosaic::Ahd, exposure: 0.5, ..opts(backend, OutputFormat::Rgb16) };
    let want = raw.decode(settings(Backend::Cpu)).unwrap();
    flashraw::gpu::set_context(first.clone());
    let before = first.submissions();
    first.inject_fault(Fault::LoseAfterSubmissions(0));
    let f = flashraw_gpu::block_on(raw.decode_gpu_async(settings(Backend::Auto))).unwrap();
    assert!(first.submissions() > before, "the GPU was not tried");
    assert!(f.stats.backend.gpu_adapter.is_none(), "not a CPU decode");
    let why = f.stats.backend.gpu_fallback.clone().expect("no reason recorded");
    assert!(why.contains("lost"), "{why}");
    assert!(f.data == want.data, "the retry changed the settings");

    let Some(second) = pretend_hardware() else { return };
    flashraw::gpu::set_context(second.clone());
    second.inject_fault(Fault::LoseAfterSubmissions(0));
    let e = raw.decode(settings(Backend::Gpu)).unwrap_err();
    assert!(lost(&e), "{e}");
    // The application's device is not replaced behind its back.
    let e = raw.decode(settings(Backend::Gpu)).unwrap_err();
    assert!(lost(&e) && e.to_string().contains("set_context"), "{e}");
}

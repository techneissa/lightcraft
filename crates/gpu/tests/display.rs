//! Renders handed to the window as textures (`render_display` on an adopted device): the texture
//! holds exactly the pixels a readback render returns, the histogram matches, and what can't be a
//! texture (overlays, a window grown by spots) comes back as pixels. Own process: adopting a
//! device is once per process. Skips (passes with a note) without an adapter.

use std::sync::Arc;

use lightcraft_develop::{DevelopSettings, Spot};
use lightcraft_geom::Point;
use lightcraft_gpu::{Output, wgpu};
use lightcraft_pipeline::{Overlay, PixelWindow, Quality, RenderRequest, SourceInfo, StageCache};
use lightcraft_raster::Histogram;

/// A device made the way eframe makes the window's (adapter limits, the window's backends).
fn window_device() -> Option<(wgpu::Device, wgpu::Queue, wgpu::AdapterInfo)> {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = lightcraft_gpu::backend::window_backends();
    desc.backend_options = lightcraft_gpu::backend::backend_options();
    let instance = wgpu::Instance::new(desc);
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).ok()?;
    let info = adapter.get_info();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("test window"),
        required_limits: adapter.limits(),
        ..Default::default()
    }))
    .ok()?;
    Some((device, queue, info))
}

#[test]
fn display_renders_match_readback_renders() {
    // switched off for the process (`LIGHTCRAFT_GPU=0`): there is no device to adopt
    if let Some(reason) = lightcraft_gpu::env_off_reason() {
        lightcraft_testkit::skip!(Gpu, "{reason}");
        return;
    }
    let Some((device, queue, info)) = window_device() else {
        lightcraft_testkit::skip!(Gpu, "no GPU adapter");
        return;
    };
    if info.device_type == wgpu::DeviceType::Cpu {
        lightcraft_testkit::skip!(Gpu, "software adapter");
        return;
    }
    lightcraft_gpu::adopt_window_device(device.clone(), queue.clone(), info).expect("adopted");
    assert!(lightcraft_gpu::on_window_device());
    let raw = SourceInfo { raw: true, ..Default::default() };
    let mut s = DevelopSettings::default();
    s.light.exposure = 0.5;
    s.light.highlights = -40.0;
    s.effects.clarity = 20.0;
    s.detail.nr_luminance = 20.0;
    s.grain.amount = 20.0;
    // Row padding, draft and full quality, and histogram subsampling over one megapixel.
    for (w, h, quality) in [(640, 427, Quality::Full), (1000, 667, Quality::Draft), (1280, 801, Quality::Full)] {
        let src = Arc::new(lightcraft_scenes::demo_library()[0].render(w, h));
        let req = RenderRequest { quality, ..RenderRequest::fit(w, h) };
        let stages = StageCache::default();
        let pixels = lightcraft_gpu::render(&src, &raw, &s, &req, Some(&stages)).expect("gpu render");
        match lightcraft_gpu::render_display(&src, &raw, &s, &req, Some(&stages)).expect("display render") {
            Output::Display { frame, histogram } => {
                assert_eq!((frame.width, frame.height), (pixels.image.width, pixels.image.height));
                let shown = lightcraft_gpu::read_texture(&device, &queue, &frame.texture, frame.width, frame.height).expect("readback");
                assert!(shown.data == pixels.image.data, "{w}×{h}: the texture holds the readback's pixels");
                assert_eq!(histogram, pixels.histogram);
                assert_eq!(histogram, Histogram::of_srgb8(&shown), "{w}×{h}: CPU histogram");
            }
            Output::Image(_) | Output::Masks(_) | Output::ImageFit(..) => panic!("{w}×{h}: expected a texture"),
        }
    }
    // overlays are drawn on the CPU, and a window that spots grew is cut there: pixels
    let src = Arc::new(lightcraft_scenes::demo_library()[0].render(3000, 2000));
    let req = RenderRequest { overlay: Overlay::Spots(50), ..RenderRequest::fit(800, 800) };
    assert!(matches!(lightcraft_gpu::render_display(&src, &raw, &s, &req, None), Some(Output::Image(_))), "overlay");
    // Display profile primaries + GPU sRGB histogram + TRC curve LUT + GPU Lanczos fit
    let p3 = lightcraft_pipeline::DisplaySpace::of(lightcraft_pipeline::OutputSpace::DisplayP3, 42).expect("p3");
    let small = Arc::new(lightcraft_scenes::demo_library()[0].render(960, 640));
    let req_p3 = RenderRequest { display: Some(p3), ..RenderRequest::fit(960, 640) };
    let (pixels_p3, fit_cpu) = lightcraft_gpu::try_render_fit(&small, &raw, &s, &req_p3, None, (480, 320)).expect("gpu p3 fit");
    let fit_cpu = fit_cpu.expect("fitted on device");
    let mut curves = [[0u8; 256]; 3];
    for c in 0..3 {
        for i in 0..256 {
            curves[c][i] = ((i as f32 / 255.0).powf(0.9 + 0.05 * c as f32) * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        }
    }
    match lightcraft_gpu::render_display_for(&small, &raw, &s, &req_p3, None, Some((480, 320)), Some(&curves)).expect("display p3 fit+curves") {
        Output::Display { frame, histogram } => {
            assert_eq!((frame.width, frame.height), (fit_cpu.width, fit_cpu.height));
            let shown = lightcraft_gpu::read_texture(&device, &queue, &frame.texture, frame.width, frame.height).expect("readback");
            let expected: Vec<[u8; 4]> =
                fit_cpu.data.iter().map(|p| [curves[0][p[0] as usize], curves[1][p[1] as usize], curves[2][p[2] as usize], p[3]]).collect();
            assert_eq!(shown.data, expected, "GPU Lanczos fit + display curve LUT matches CPU");
            assert_eq!(histogram.total, pixels_p3.histogram.total, "sRGB histogram samples the same grid");
            // Display P3 values differ from sRGB on saturated colours; verify the GPU sRGB histogram matches CPU conversion
            let srgb_from_p3 = lightcraft_pipeline::OutputSpace::Srgb.from_working();
            let to_srgb_m: [[f32; 3]; 3] =
                std::array::from_fn(|r| std::array::from_fn(|c| (0..3).map(|k| srgb_from_p3[r][k] * p3.to_working[k][c]).sum()));
            let cpu_srgb: Vec<[u8; 4]> = pixels_p3
                .image
                .data
                .iter()
                .map(|p| {
                    let lin = [
                        lightcraft_color::transfer::srgb_to_linear(p[0] as f32 / 255.0),
                        lightcraft_color::transfer::srgb_to_linear(p[1] as f32 / 255.0),
                        lightcraft_color::transfer::srgb_to_linear(p[2] as f32 / 255.0),
                    ];
                    let s = std::array::from_fn::<_, 3, _>(|r| {
                        let v = (to_srgb_m[r][0] * lin[0] + to_srgb_m[r][1] * lin[1] + to_srgb_m[r][2] * lin[2]).clamp(0.0, 1.0);
                        (lightcraft_color::transfer::linear_to_srgb(v) * 255.0 + 0.5).clamp(0.0, 255.0) as u8
                    });
                    [s[0], s[1], s[2], 255]
                })
                .collect();
            let want_hist = lightcraft_raster::Histogram::of_srgb8(&lightcraft_raster::Rgba8 {
                width: pixels_p3.image.width,
                height: pixels_p3.image.height,
                data: cpu_srgb,
            });
            let mean = |bins: &[u32]| {
                let sum: u64 = bins.iter().enumerate().map(|(i, &c)| i as u64 * c as u64).sum();
                sum as f64 / bins.iter().map(|&c| c as u64).sum::<u64>().max(1) as f64
            };
            assert!((mean(&histogram.r) - mean(&want_hist.r)).abs() < 0.25, "red sRGB histogram");
            assert!((mean(&histogram.g) - mean(&want_hist.g)).abs() < 0.25, "green sRGB histogram");
            assert!((mean(&histogram.b) - mean(&want_hist.b)).abs() < 0.25, "blue sRGB histogram");
        }
        Output::Image(_) | Output::Masks(_) | Output::ImageFit(..) => panic!("expected a display texture for Display P3"),
    }
    s.spots = vec![Spot { points: vec![Point::new(0.5, 0.5)], size: 0.02, source_offset: Some(Point::new(0.15, 0.0)), ..Default::default() }];
    let req = RenderRequest { window: Some(PixelWindow { x: 1200, y: 800, w: 500, h: 400 }), ..RenderRequest::fit(3000, 2000) };
    match lightcraft_gpu::render_display(&src, &raw, &s, &req, None) {
        Some(Output::Image(r)) => assert_eq!((r.image.width, r.image.height), (500, 400)),
        _ => panic!("a grown window comes back as pixels"),
    }
}

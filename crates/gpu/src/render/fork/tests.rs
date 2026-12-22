//! Tests of the fork in `render.rs`.

use super::gpu_colour_noise;
use crate::render::*;

/// However small its passes, a render submits them before there are [`FLUSH_PASSES`] (issue #82).
#[test]
fn a_render_submits_its_passes_in_bounded_batches() {
    let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(gpu) = crate::device() else {
        lightcraft_testkit::skip!(Gpu, "no GPU device");
        return;
    };
    let _scope = crate::ctx::RenderScope::new(gpu);
    let mut cx = Cx::new(gpu);
    let (a, b) = (gpu.upload(&[1.0f32; 64]), gpu.buffer(16));
    for _ in 0..3 * FLUSH_PASSES + 7 {
        map(&mut cx, "subsample", 16, &[4], [Some(&a), None, None], &b);
    }
    let most = cx.most_passes();
    cx.flush();
    assert!(most <= FLUSH_PASSES, "{most} passes in one submission");
}

/// Free device memory unknown (a Mac): the app's share sizes the joint colour NR's bands, so a 33 MP frame is
/// not one band the size of the frame (issue #409), and a tiny share still keeps half of each band.
#[test]
fn a_small_share_filters_a_33_mp_frame_in_bands() {
    let (w, h) = (7008, 4672);
    let halo = joint_halo(&lightcraft_pipeline::nrc_joint::scale_plan(20.0, w, h));
    let rows = band_rows(None, 256 << 20, w, h, halo);
    assert!(rows < h && rows > 2 * halo, "several bands, each keeping rows: {rows} of {h}, halo {halo}");
    let tiny = band_rows(None, 0, w, h, halo);
    assert!(tiny - 2 * halo >= 2 * halo && tiny <= rows, "at least half of a band is kept: {tiny}, halo {halo}");
}

/// `gpu_colour_noise` matches CPU `colour_noise_memo` (`noise_from_wb_tiles`) tightly on
/// multi-tile whole-frame renders (both 1:1 and downscaled Fit, neutral and shifted WB).
#[test]
fn gpu_colour_noise_matches_cpu_noise_from_wb_tiles() {
    let _serial = crate::DEVICE_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(gpu) = crate::device() else {
        let why = crate::unavailable_reason().unwrap_or_default();
        assert!(!why.contains("kernels failed to build"), "{why}");
        lightcraft_testkit::skip!(Gpu, "no GPU adapter");
        return;
    };
    let _scope = crate::ctx::RenderScope::new(gpu);
    // Synthetic noisy multi-tile scene (> 12×12×128×128 = 2.36 MP so `nrc_joint::tiles` uses 144 tiles).
    let make_scene = |w: usize, h: usize| -> Arc<Rgb32f> {
        Arc::new(Rgb32f::from_fn(w, h, |x, y| {
            let u = x as f32 / w as f32;
            let v = y as f32 / h as f32;
            let base = 0.04 + 0.45 * u * (1.0 - 0.3 * v);
            let mut h1 = (x as u32).wrapping_mul(374_761_393).wrapping_add((y as u32).wrapping_mul(668_265_263));
            h1 = (h1 ^ (h1 >> 13)).wrapping_mul(1_274_126_177);
            let n1 = ((h1 ^ (h1 >> 16)) as f32 / u32::MAX as f32) - 0.5;
            let h2 = h1.wrapping_mul(2_246_822_519).wrapping_add(326_648_991);
            let n2 = ((h2 ^ (h2 >> 16)) as f32 / u32::MAX as f32) - 0.5;
            let h3 = h2.wrapping_mul(668_265_263).wrapping_add(1_274_126_177);
            let n3 = ((h3 ^ (h3 >> 16)) as f32 / u32::MAX as f32) - 0.5;
            let sigma = 0.02 + 0.06 * base.sqrt();
            [(base * 1.05 + sigma * n1).max(0.0), (base * 0.98 + sigma * 0.5 * n2).max(0.0), (base * 0.92 + sigma * n3).max(0.0)]
        }))
    };
    let info = SourceInfo { raw: true, as_shot_temp: 5500.0, as_shot_tint: 0.0, ..Default::default() };
    let cases = [("1:1 2400x1600", make_scene(2400, 1600), 2400, 1600), ("fit 3600x2400->2400x1600", make_scene(3600, 2400), 2400, 1600)];
    for (label, src, fw, fh) in cases {
        let mut max_rel_alpha = 0.0f32;
        let mut max_rel_beta = 0.0f32;
        let mut max_rel_ymax = 0.0f32;
        for (temp, tint) in [(5500.0, 0.0), (6800.0, 15.0), (4200.0, -20.0)] {
            let mut s = DevelopSettings::default();
            s.detail.nr_color = 25.0;
            s.wb.mode = lightcraft_develop::WbMode::Custom;
            s.wb.temp = temp;
            s.wb.tint = tint;
            let req = RenderRequest::fit(fw, fh);
            let plan = lightcraft_pipeline::plan(&src, &info, &s, &req);
            let cpu = lightcraft_pipeline::colour_noise_memo(&src, &info, &plan, None).expect("cpu noise");
            let mut cx = Cx::new(gpu);
            let mut host = Host::default();
            let sampled = sample_stage(&mut cx, &src, &plan, None, false, &mut host);
            let got = gpu_colour_noise(&mut cx, &sampled, &info, &plan).expect("gpu noise");
            let rel = |a: f32, b: f32| (a - b).abs() / a.abs().max(b.abs()).max(1e-12);
            for i in 0..3 {
                max_rel_alpha = max_rel_alpha.max(rel(got.model.alpha[i], cpu.model.alpha[i]));
                max_rel_beta = max_rel_beta.max(rel(got.model.beta[i], cpu.model.beta[i]));
                max_rel_ymax = max_rel_ymax.max(rel(got.ymax[i], cpu.ymax[i]));
            }
        }
        eprintln!("gpu_colour_noise vs cpu ({label}): max rel diff alpha={max_rel_alpha:.2e}, beta={max_rel_beta:.2e}, ymax={max_rel_ymax:.2e}");
        assert!(max_rel_alpha < 1e-4, "{label}: alpha rel diff {max_rel_alpha}");
        assert!(max_rel_beta < 1e-4, "{label}: beta rel diff {max_rel_beta}");
        assert!(max_rel_ymax < 1e-4, "{label}: ymax rel diff {max_rel_ymax}");
    }
}

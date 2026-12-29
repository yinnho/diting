use std::sync::Arc;

use diting_layout::paint::{Canvas, execute_band};
use diting_layout::svg::{SvgOp, SvgRender};
use diting_layout::{DecodedImage, PaintItem, Rect};

use crate::{
    Canvas2dCmd, DirtyRegionJob, GpuSurfaceId, canvas2d_destroy, canvas2d_execute,
    canvas2d_readback, clear_gpu_caches, destroy_gpu_surface, dmabuf, execute_band_gpu_force,
    gpu_info, surface_readback_full, surface_render_full, surface_scroll_shift,
};

fn max_channel_diff(a: &[u8], b: &[u8]) -> (u8, usize) {
    assert_eq!(a.len(), b.len());
    let mut max_d = 0u8;
    let mut diff_px = 0usize;
    for (pa, pb) in a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0.iter()) {
        let d = pa
            .iter()
            .zip(pb.iter())
            .map(|(&x, &y)| x.abs_diff(y))
            .max()
            .unwrap_or(0);
        if d > max_d {
            max_d = d;
        }
        if d > 2 {
            diff_px += 1;
        }
    }
    (max_d, diff_px)
}

fn render_pair(items: &[PaintItem], w: usize, h: usize, bg: [u8; 4]) -> Option<(Canvas, Canvas)> {
    let fonts = diting_layout::diting_fonts::font_book();
    let mut cpu = Canvas::new_filled(w, h, bg);
    execute_band(items, &fonts, &mut cpu, 0.0, 0.0);

    let mut gpu = Canvas::new_filled(w, h, bg);
    if !execute_band_gpu_force(items, &fonts, &mut gpu, 0.0, 0.0) {
        return None;
    }
    Some((cpu, gpu))
}

#[test]
fn gpu_info_does_not_panic() {
    let info = gpu_info();
    eprintln!("diting_gpu info: {info:?}");
    #[cfg(target_os = "macos")]
    if std::env::var_os("CI").is_none() {
        assert!(
            info.available,
            "macOS Metal GPU should initialize cleanly: {info:?}"
        );
    }
    if info.available {
        assert!(!info.adapter_name.is_empty());
        assert_ne!(info.backend, "none");
    } else {
        assert!(info.reason.is_some());
    }
}

#[test]
fn gpu_matches_cpu_solid_rounded_gradient_border_and_shadow() {
    let items = vec![
        PaintItem::Bg {
            rect: Rect {
                x: 20.0,
                y: 20.0,
                width: 140.0,
                height: 100.0,
            },
            color: [30, 64, 175, 255],
            radius: 18.0,
        },
        PaintItem::BgGradient {
            rect: Rect {
                x: 180.0,
                y: 20.0,
                width: 180.0,
                height: 120.0,
            },
            stops: vec![(0.0, [248, 113, 113, 255]), (1.0, [56, 189, 248, 255])],
            css_deg: 180.0,
            radii: [(20.0, 20.0); 4],
        },
        PaintItem::Border {
            rect: Rect {
                x: 180.0,
                y: 20.0,
                width: 180.0,
                height: 120.0,
            },
            widths: [4.0, 4.0, 4.0, 4.0],
            color: [250, 204, 21, 255],
            radii: [(20.0, 20.0); 4],
        },
        PaintItem::BoxShadow {
            rect: Rect {
                x: 40.0,
                y: 170.0,
                width: 140.0,
                height: 80.0,
            },
            color: [0, 0, 0, 160],
            radii: [(16.0, 16.0); 4],
            dx: 6.0,
            dy: 8.0,
            blur: 14.0,
            spread: 2.0,
            inset: false,
        },
        PaintItem::BgCorner {
            rect: Rect {
                x: 40.0,
                y: 170.0,
                width: 140.0,
                height: 80.0,
            },
            color: [16, 185, 129, 255],
            radii: [(16.0, 16.0); 4],
        },
        PaintItem::BoxShadow {
            rect: Rect {
                x: 40.0,
                y: 170.0,
                width: 140.0,
                height: 80.0,
            },
            color: [255, 255, 255, 120],
            radii: [(16.0, 16.0); 4],
            dx: 0.0,
            dy: 2.0,
            blur: 8.0,
            spread: 0.0,
            inset: true,
        },
    ];

    let Some((cpu, gpu)) = render_pair(&items, 400, 300, [15, 23, 42, 255]) else {
        return; // Headless CI without GPU adapter.
    };
    let (max_d, diff_px) = max_channel_diff(&cpu.data, &gpu.data);
    assert!(
        diff_px <= 120,
        "GPU vs CPU diff too high: max_channel_diff={max_d}, diff_px(>2)={diff_px} / {}",
        400 * 300
    );
}

#[test]
fn gpu_matches_cpu_rounded_clip_scaled_canvas_svg_and_affine() {
    // 30x50 checkerboard texture stretched to 120x200 inside a rounded clip.
    let (sw, sh) = (30u32, 50u32);
    let mut src_rgba = vec![0u8; (sw * sh * 4) as usize];
    for y in 0..sh {
        for x in 0..sw {
            let i = ((y * sw + x) * 4) as usize;
            let checker = ((x / 5) + (y / 5)) % 2 == 0;
            src_rgba[i..i + 4].copy_from_slice(if checker {
                &[239, 68, 68, 255]
            } else {
                &[56, 189, 248, 255]
            });
        }
    }
    let img = DecodedImage::new(sw, sh, src_rgba);
    let svg = Arc::new(SvgRender {
        view_box: Some((0.0, 0.0, 24.0, 24.0)),
        user_scale: 1.0,
        ops: vec![SvgOp::Fill {
            polys: vec![vec![(2.0, 2.0), (22.0, 2.0), (12.0, 22.0)]],
            color: [250, 204, 21, 255],
        }],
        content_hash: 0x1234_5678_9abc_def0,
        ..Default::default()
    });

    let angle = 20.0_f32.to_radians();
    let (s, c) = angle.sin_cos();
    let items = vec![
        PaintItem::ClipRounded {
            rect: Rect {
                x: 16.0,
                y: 16.0,
                width: 120.0,
                height: 200.0,
            },
            radii: [(24.0, 24.0); 4],
        },
        PaintItem::Image {
            rect: Rect {
                x: 16.0,
                y: 16.0,
                width: 120.0,
                height: 200.0,
            },
            paint_rect: Rect {
                x: 16.0,
                y: 16.0,
                width: 120.0,
                height: 200.0,
            },
            image: img,
            alpha: 1.0,
        },
        PaintItem::PopClip,
        PaintItem::Svg {
            rect: Rect {
                x: 160.0,
                y: 30.0,
                width: 64.0,
                height: 64.0,
            },
            render: svg,
            alpha: 1.0,
        },
        PaintItem::SetXf {
            xf: [c, s, -s, c, 210.0, 150.0],
        },
        PaintItem::Bg {
            rect: Rect {
                x: -30.0,
                y: -20.0,
                width: 60.0,
                height: 40.0,
            },
            color: [168, 85, 247, 255],
            radius: 6.0,
        },
        PaintItem::ClearXf,
    ];

    let Some((cpu, gpu)) = render_pair(&items, 300, 250, [10, 15, 25, 255]) else {
        return;
    };
    let (max_d, diff_px) = max_channel_diff(&cpu.data, &gpu.data);
    assert!(
        diff_px <= 160,
        "GPU vs CPU rounded-canvas/svg/affine diff too high: max_d={max_d}, diff_px={diff_px}"
    );
}

#[test]
fn gpu_backdrop_filter_blurs_inside_rounded_box_only() {
    let items = vec![
        // Left half red, right half blue.
        PaintItem::Bg {
            rect: Rect {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 200.0,
            },
            color: [220, 40, 40, 255],
            radius: 0.0,
        },
        PaintItem::Bg {
            rect: Rect {
                x: 100.0,
                y: 0.0,
                width: 100.0,
                height: 200.0,
            },
            color: [40, 100, 220, 255],
            radius: 0.0,
        },
        // Frosted glass card straddling the seam.
        PaintItem::BackdropFilter {
            rect: Rect {
                x: 50.0,
                y: 50.0,
                width: 100.0,
                height: 100.0,
            },
            radii: [(20.0, 20.0); 4],
            blur: 10.0,
        },
    ];
    let Some((_, gpu)) = render_pair(&items, 200, 200, [0, 0, 0, 255]) else {
        return;
    };
    let px = |x: usize, y: usize| -> [u8; 4] {
        let i = (y * 200 + x) * 4;
        [
            gpu.data[i],
            gpu.data[i + 1],
            gpu.data[i + 2],
            gpu.data[i + 3],
        ]
    };
    // Outside glass card stays sharp red & sharp blue.
    assert_eq!(px(10, 10), [220, 40, 40, 255]);
    assert_eq!(px(190, 10), [40, 100, 220, 255]);
    // Inside glass card at seam (100, 100) blurs red + blue together (both R and B > 90).
    let seam = px(100, 100);
    assert!(
        seam[0] > 90 && seam[2] > 90,
        "expected blurred seam mix at (100,100), got {seam:?}"
    );
    clear_gpu_caches();
}

#[test]
fn gpu_matches_cpu_text_item_tile_caching() {
    let items = vec![
        PaintItem::Bg {
            rect: Rect {
                x: 0.0,
                y: 0.0,
                width: 240.0,
                height: 80.0,
            },
            color: [17, 24, 39, 255],
            radius: 12.0,
        },
        PaintItem::Text {
            text: "SCORE 2048".to_string(),
            font_size: 28.0,
            bold: true,
            color: [255, 255, 255, 255],
            line_height: 36.0,
            x: 20.0,
            y: 22.0,
            wrap_at: 200.0,
            gradient: None,
            decorations: Default::default(),
            mono: false,
            word_spacing: 0.0,
            truncate_at: None,
            tokens: None,
            ws: diting_css::WhiteSpace::Normal,
            text_shadow: None,
            small_caps: false,
            han: None,
            last_line_align: None,
            src: None,
        },
    ];
    let Some((cpu, gpu)) = render_pair(&items, 240, 80, [9, 13, 22, 255]) else {
        return;
    };
    let (max_d, diff_px) = max_channel_diff(&cpu.data, &gpu.data);
    assert!(
        diff_px <= 16,
        "GPU vs CPU text diff too high: max_d={max_d}, diff_px={diff_px}"
    );
}

#[test]
fn gpu_blur_reuses_oversized_pool_without_bleed() {
    // First frame allocates a large pooled blur texture filled with bright green.
    let big = vec![
        PaintItem::Bg {
            rect: Rect {
                x: 0.0,
                y: 0.0,
                width: 300.0,
                height: 300.0,
            },
            color: [0, 255, 0, 255],
            radius: 0.0,
        },
        PaintItem::BackdropFilter {
            rect: Rect {
                x: 20.0,
                y: 20.0,
                width: 260.0,
                height: 260.0,
            },
            radii: [(8.0, 8.0); 4],
            blur: 14.0,
        },
    ];
    if render_pair(&big, 300, 300, [0, 255, 0, 255]).is_none() {
        return;
    }

    // Second frame blurs a smaller pure-blue region into the same oversized pool.
    let small = vec![
        PaintItem::Bg {
            rect: Rect {
                x: 0.0,
                y: 0.0,
                width: 140.0,
                height: 140.0,
            },
            color: [20, 40, 220, 255],
            radius: 0.0,
        },
        PaintItem::BackdropFilter {
            rect: Rect {
                x: 20.0,
                y: 20.0,
                width: 100.0,
                height: 100.0,
            },
            radii: [(8.0, 8.0); 4],
            blur: 14.0,
        },
    ];
    let Some((_, gpu)) = render_pair(&small, 140, 140, [20, 40, 220, 255]) else {
        return;
    };
    for y in 24..116 {
        for x in 24..116 {
            let i = (y * 140 + x) * 4;
            assert!(
                gpu.data[i + 1] <= 46,
                "stale green bled from oversized blur pool at ({x},{y}): {:?}",
                &gpu.data[i..i + 4]
            );
        }
    }
    clear_gpu_caches();
}

#[test]
fn gpu_dispatch_heuristic_selects_heavy_and_skips_tiny() {
    use crate::encoder::is_gpu_worthwhile;

    let glass = vec![PaintItem::BackdropFilter {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            width: 200.0,
            height: 200.0,
        },
        radii: [(16.0, 16.0); 4],
        blur: 18.0,
    }];
    assert!(is_gpu_worthwhile(&glass, 200, 200, 0.0, 0.0));
    // Off-rect glass card does not trigger GPU for an unrelated dirty rect.
    assert!(!is_gpu_worthwhile(&glass, 200, 200, 500.0, 500.0));

    let tiny_solid = vec![PaintItem::Bg {
        rect: Rect {
            x: 0.0,
            y: 0.0,
            width: 120.0,
            height: 200.0,
        },
        color: [255, 0, 0, 255],
        radius: 12.0,
    }];
    assert!(!is_gpu_worthwhile(&tiny_solid, 160, 220, 0.0, 0.0));

    let with_blend = vec![
        PaintItem::BlendBegin {
            mode: diting_css::MixBlendMode::Multiply,
        },
        glass[0].clone(),
        PaintItem::BlendEnd,
    ];
    assert!(!is_gpu_worthwhile(&with_blend, 1080, 2252, 0.0, 0.0));
}

#[test]
fn gpu_dirty_batch_single_submission_matches_cpu_with_crop() {
    let items = vec![
        PaintItem::Bg {
            rect: Rect {
                x: 0.0,
                y: 0.0,
                width: 320.0,
                height: 240.0,
            },
            color: [16, 24, 42, 255],
            radius: 0.0,
        },
        PaintItem::Bg {
            rect: Rect {
                x: 16.0,
                y: 16.0,
                width: 96.0,
                height: 64.0,
            },
            color: [239, 68, 68, 255],
            radius: 12.0,
        },
        PaintItem::Bg {
            rect: Rect {
                x: 180.0,
                y: 120.0,
                width: 112.0,
                height: 88.0,
            },
            color: [56, 189, 248, 255],
            radius: 16.0,
        },
    ];
    let fonts = diting_layout::diting_fonts::font_book();
    let jobs = [
        DirtyRegionJob {
            dirty: [10, 10, 120, 90],
            raster: [0, 0, 130, 100],
        },
        DirtyRegionJob {
            dirty: [170, 110, 300, 220],
            raster: [160, 100, 320, 240],
        },
    ];
    let Some(batch) = crate::context::with_renderer(|r| {
        crate::encoder::batch::render_dirty_batch_gpu(
            r,
            &items,
            &fonts,
            [16, 24, 42, 255],
            0.0,
            0.0,
            &jobs,
        )
    })
    .flatten() else {
        return;
    };
    assert_eq!(batch.len(), 2);
    for (job, gpu_px) in jobs.iter().zip(batch.iter()) {
        let w = (job.dirty[2] - job.dirty[0]) as usize;
        let h = (job.dirty[3] - job.dirty[1]) as usize;
        let mut cpu = Canvas::new_filled(w, h, [16, 24, 42, 255]);
        execute_band(
            &items,
            &fonts,
            &mut cpu,
            job.dirty[0] as f32,
            job.dirty[1] as f32,
        );
        let (max_d, diff_px) = max_channel_diff(&cpu.data, gpu_px);
        assert!(
            max_d <= 2 && diff_px == 0,
            "batch job {:?} mismatch: max_d={max_d}, diff_px={diff_px}",
            job.dirty
        );
    }
}

#[test]
fn gpu_persistent_surface_full_patch_and_scroll_shift_match_cpu() {
    let items_v1 = vec![
        PaintItem::Bg {
            rect: Rect {
                x: 0.0,
                y: 0.0,
                width: 200.0,
                height: 300.0,
            },
            color: [12, 18, 30, 255],
            radius: 0.0,
        },
        PaintItem::Bg {
            rect: Rect {
                x: 20.0,
                y: 40.0,
                width: 160.0,
                height: 60.0,
            },
            color: [34, 197, 94, 255],
            radius: 10.0,
        },
        PaintItem::Bg {
            rect: Rect {
                x: 20.0,
                y: 160.0,
                width: 160.0,
                height: 80.0,
            },
            color: [59, 130, 246, 255],
            radius: 10.0,
        },
    ];
    let fonts = diting_layout::diting_fonts::font_book();
    let sid = GpuSurfaceId::alloc();
    if surface_render_full(
        sid,
        200,
        200,
        &items_v1,
        &fonts,
        [12, 18, 30, 255],
        0.0,
        0.0,
        false,
    )
    .is_none()
    {
        return;
    }
    // Scroll down by 40px (content shifts up by -40px, exposing bottom strip [0..200, 160..200]).
    assert!(
        surface_scroll_shift(
            sid,
            200,
            200,
            0,
            -40,
            &items_v1,
            &fonts,
            [12, 18, 30, 255],
            0.0,
            40.0,
            &[[0, 160, 200, 200]],
            false,
        )
        .is_some()
    );
    let Some((rw, rh, gpu_full)) = surface_readback_full(sid) else {
        panic!("surface_readback_full failed");
    };
    destroy_gpu_surface(sid);
    assert_eq!((rw, rh), (200, 200));

    let mut cpu = Canvas::new_filled(200, 200, [12, 18, 30, 255]);
    execute_band(&items_v1, &fonts, &mut cpu, 0.0, 40.0);
    let (max_d, diff_px) = max_channel_diff(&cpu.data, &gpu_full);
    assert!(
        max_d <= 2 && diff_px == 0,
        "GPU persistent surface scroll shift mismatch: max_d={max_d}, diff_px={diff_px}"
    );
}

#[test]
fn gpu_canvas2d_draw_composite_and_readback() {
    let cid = 9001u64;
    let cmds = vec![
        Canvas2dCmd::ClearAll,
        Canvas2dCmd::FillRect {
            x: 0.0,
            y: 0.0,
            w: 160.0,
            h: 120.0,
            color: [17, 24, 39, 255],
            xf: None,
        },
        Canvas2dCmd::FillRounded {
            x: 50.0,
            y: 30.0,
            w: 60.0,
            h: 60.0,
            rx: 30.0,
            ry: 30.0,
            color: [239, 68, 68, 255],
            xf: None,
        },
        Canvas2dCmd::StrokeRect {
            x: 8.0,
            y: 8.0,
            w: 144.0,
            h: 104.0,
            line_width: 4.0,
            color: [250, 204, 21, 255],
            xf: None,
        },
        Canvas2dCmd::ClearRect {
            x: 130.0,
            y: 90.0,
            w: 16.0,
            h: 16.0,
        },
    ];
    if !canvas2d_execute(cid, 160, 120, &cmds) {
        return;
    }
    let Some((rw, rh, px)) = canvas2d_readback(cid) else {
        panic!("canvas2d_readback failed");
    };
    assert_eq!((rw, rh), (160, 120));
    let at = |x: usize, y: usize| -> [u8; 4] {
        let i = (y * 160 + x) * 4;
        [px[i], px[i + 1], px[i + 2], px[i + 3]]
    };
    assert_eq!(at(80, 60), [239, 68, 68, 255], "red circle center");
    assert_eq!(at(8, 8), [250, 204, 21, 255], "yellow stroke corner");
    assert_eq!(at(138, 98), [0, 0, 0, 0], "cleared rect transparent");
    assert_eq!(at(30, 30), [17, 24, 39, 255], "background fill");

    // Composite the VRAM-resident canvas zero-copy into a page band.
    let img = DecodedImage::new_gpu_canvas(160, 120, cid);
    let items = vec![PaintItem::Image {
        rect: Rect {
            x: 20.0,
            y: 20.0,
            width: 160.0,
            height: 120.0,
        },
        paint_rect: Rect {
            x: 20.0,
            y: 20.0,
            width: 160.0,
            height: 120.0,
        },
        image: img,
        alpha: 1.0,
    }];
    let fonts = diting_layout::diting_fonts::font_book();
    let mut out = Canvas::new_filled(200, 160, [0, 0, 255, 255]);
    assert!(execute_band_gpu_force(&items, &fonts, &mut out, 0.0, 0.0));
    let page_at = |x: usize, y: usize| -> [u8; 4] {
        let i = (y * 200 + x) * 4;
        [
            out.data[i],
            out.data[i + 1],
            out.data[i + 2],
            out.data[i + 3],
        ]
    };
    assert_eq!(
        page_at(100, 80),
        [239, 68, 68, 255],
        "composited red circle"
    );
    assert_eq!(
        page_at(158, 118),
        [0, 0, 255, 255],
        "cleared canvas window shows blue page background"
    );
    canvas2d_destroy(cid);
}

#[cfg(unix)]
#[test]
fn dmabuf_scm_rights_passes_real_fd_over_unix_socketpair() {
    use std::io::{Read, Seek, SeekFrom, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::net::UnixStream;

    let (tx, rx) = UnixStream::pair().expect("socketpair");
    let mut tmp = std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(std::env::temp_dir().join(format!("diting-scm-test-{}.bin", std::process::id())))
        .expect("temp file");
    tmp.write_all(b"diting-dmabuf-zero-copy").expect("write");
    tmp.seek(SeekFrom::Start(0)).expect("seek");

    let msg = b"{\"event\":\"opened\"}\n";
    let sent = dmabuf::send_raw_fd_with_fds(tx.as_raw_fd(), msg, &[tmp.as_raw_fd()])
        .expect("send_raw_fd_with_fds");
    assert_eq!(sent, msg.len());

    let mut buf = [0u8; 64];
    let (n, fds) =
        dmabuf::recv_raw_fd_with_fds(rx.as_raw_fd(), &mut buf, 2).expect("recv_raw_fd_with_fds");
    assert_eq!(&buf[..n], msg);
    assert_eq!(fds.len(), 1);

    let mut received_file = std::fs::File::from(fds.into_iter().next().unwrap());
    let mut contents = String::new();
    received_file.read_to_string(&mut contents).expect("read");
    assert_eq!(contents, "diting-dmabuf-zero-copy");
    let _ = std::fs::remove_file(
        std::env::temp_dir().join(format!("diting-scm-test-{}.bin", std::process::id())),
    );
}

#[test]
fn gpu_clips_object_fit_cover_image_to_element_box_with_and_without_xf() {
    // 30x40 portrait texture: top 4 rows red, middle 32 rows green, bottom 4
    // rows blue. Mapped with `paint_rect` 20px taller than `rect` (cover
    // center-crop), both untransformed and under an axis-aligned translate Xf.
    let (sw, sh) = (30u32, 40u32);
    let mut rgba = vec![0u8; (sw * sh * 4) as usize];
    for y in 0..sh {
        let color: [u8; 4] = if y < 4 {
            [255, 0, 0, 255]
        } else if y >= sh - 4 {
            [0, 0, 255, 255]
        } else {
            [0, 200, 0, 255]
        };
        for x in 0..sw {
            let i = ((y * sw + x) * 4) as usize;
            rgba[i..i + 4].copy_from_slice(&color);
        }
    }
    let img = DecodedImage::new(sw, sh, rgba);
    let box_rect = Rect {
        x: 20.0,
        y: 20.0,
        width: 60.0,
        height: 60.0,
    };
    let cover_paint = Rect {
        x: 20.0,
        y: 10.0,
        width: 60.0,
        height: 80.0,
    };
    let items = vec![
        PaintItem::Image {
            rect: box_rect,
            paint_rect: cover_paint,
            image: img.clone(),
            alpha: 1.0,
        },
        PaintItem::SetXf {
            xf: [1.0, 0.0, 0.0, 1.0, 100.0, 0.0],
        },
        PaintItem::Image {
            rect: box_rect,
            paint_rect: cover_paint,
            image: img,
            alpha: 1.0,
        },
        PaintItem::ClearXf,
    ];

    let bg = [15, 23, 42, 255];
    let Some((cpu, gpu)) = render_pair(&items, 200, 100, bg) else {
        return; // Headless CI without GPU adapter.
    };
    let at = |c: &Canvas, x: usize, y: usize| -> [u8; 4] {
        let i = (y * 200 + x) * 4;
        [c.data[i], c.data[i + 1], c.data[i + 2], c.data[i + 3]]
    };
    for cx in [50usize, 150usize] {
        assert_eq!(
            at(&gpu, cx, 50),
            [0, 200, 0, 255],
            "tile center x={cx} must render green middle band on GPU"
        );
        assert_eq!(
            at(&gpu, cx, 14),
            bg,
            "cover overflow above tile x={cx} must be clipped on GPU"
        );
        assert_eq!(
            at(&gpu, cx, 85),
            bg,
            "cover overflow below tile x={cx} must be clipped on GPU"
        );
    }
    let (max_d, diff_px) = max_channel_diff(&cpu.data, &gpu.data);
    assert_eq!(
        diff_px, 0,
        "GPU cover clip must match CPU pixel-for-pixel: max_d={max_d}, diff_px={diff_px}"
    );
}

#[test]
fn gpu_present_blit_swizzles_rgba_to_opaque_xrgb8888() {
    let out = crate::context::with_renderer(|r| {
        let (w, h) = (8u32, 4u32);
        let src = r.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("test.src_rgba"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        let dst = r.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("test.dst_bgra"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        // Fill distinct pixels including semi-transparent alpha (0x40) to verify
        // both R<->B channel swap and opaque X = 0xFF output.
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                rgba[idx] = (10 + x * 20) as u8; // R
                rgba[idx + 1] = (40 + y * 50) as u8; // G
                rgba[idx + 2] = (200 - x * 15) as u8; // B
                rgba[idx + 3] = 0x40; // A (must become 0xFF in XRGB8888)
            }
        }
        r.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &src,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &rgba,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        let dst_view = dst.create_view(&wgpu::TextureViewDescriptor::default());
        let bpr = crate::target::aligned_bytes_per_row(w);
        r.targets
            .ensure_readback_bytes(&r.device, u64::from(bpr) * u64::from(h))
            .expect("readback buf");
        let mut encoder = r
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("test.present_blit"),
            });
        crate::vk_dmabuf_export::encode_rgba_to_bgra_blit(r, &mut encoder, &src, &dst_view);
        assert!(
            r.targets
                .encode_copy_region_to_readback(&mut encoder, &dst, 0, 0, w, h, 0, bpr)
        );
        r.queue.submit(Some(encoder.finish()));
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        assert!(r.targets.finish_readback(&r.device, w, h, bpr, &mut bgra));
        (rgba, bgra)
    });
    let Some((rgba, bgra)) = out else {
        return; // No hardware GPU in CI headless container.
    };
    for (src_px, dst_px) in rgba.as_chunks::<4>().0.iter().zip(bgra.as_chunks::<4>().0) {
        assert_eq!(
            *dst_px,
            [src_px[2], src_px[1], src_px[0], 0xFF],
            "present blit must convert RGBA {src_px:?} -> XRGB8888 [B,G,R,0xFF]"
        );
    }
}

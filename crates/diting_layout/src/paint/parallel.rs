//! Zero-idle-CPU stripe-parallel band execution and bounded parallel mapping.
//!
//! Uses `std::thread::scope` (100% safe Rust, zero persistent background
//! threads = guaranteed 0% idle CPU and zero thread-pool leaks, zero cloning
//! of `&[PaintItem]`). Stripe scratch `Vec<u8>` buffers are recycled through a
//! tiny bounded pool so steady-state frames incur zero heap/`mmap` churn.

use std::sync::{Mutex, OnceLock};

use super::band::execute_band;
use super::canvas::Canvas;
use crate::{FontBook, PaintItem};

/// Maximum parallel workers (including the caller thread).
const MAX_WORKERS: usize = 4;
/// Minimum canvas pixel count to engage horizontal stripe parallelism.
const MIN_PARALLEL_PIXELS: usize = 96_000;
/// Minimum canvas height (px) to split into horizontal stripes.
const MIN_PARALLEL_HEIGHT: usize = 128;
/// Maximum stripe scratch buffer capacity retained in the pool (8 MiB).
const MAX_POOLED_STRIPE_BYTES: usize = 8 * 1024 * 1024;

#[inline]
fn worker_count() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .clamp(1, MAX_WORKERS)
}

fn stripe_buf_pool() -> &'static Mutex<Vec<Vec<u8>>> {
    static POOL: OnceLock<Mutex<Vec<Vec<u8>>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(Vec::with_capacity(MAX_WORKERS)))
}

fn take_stripe_buf(init: &[u8]) -> Vec<u8> {
    let mut buf = stripe_buf_pool()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .pop()
        .unwrap_or_default();
    if buf.len() == init.len() {
        buf.copy_from_slice(init);
    } else {
        buf.clear();
        buf.extend_from_slice(init);
    }
    buf
}

fn return_stripe_buf(buf: Vec<u8>) {
    if buf.capacity() > MAX_POOLED_STRIPE_BYTES {
        return;
    }
    let mut pool = stripe_buf_pool().lock().unwrap_or_else(|e| e.into_inner());
    if pool.len() < MAX_WORKERS {
        pool.push(buf);
    }
}

/// Replay `items` onto `out` shifted by `(-dx, -dy)`, splitting large canvases
/// into 2..=4 contiguous horizontal stripes executed across `std::thread::scope`.
///
/// Output is byte-for-byte identical to [`execute_band`]: each stripe uses the
/// full logical canvas height and exact `(dx, dy)` while backing only its own
/// `[row_offset..row_end)` rows, so clip stacks, rounding, and affine inverses
/// match serial execution on every pixel.
pub fn execute_band_parallel(
    items: &[PaintItem],
    fonts: &FontBook,
    out: &mut Canvas,
    dx: f32,
    dy: f32,
) {
    let parallelism = worker_count();
    let total_px = out.width.saturating_mul(out.height);
    if parallelism <= 1
        || out.width == 0
        || out.height < MIN_PARALLEL_HEIGHT
        || total_px < MIN_PARALLEL_PIXELS
        || out.row_offset != 0
        || out.row_end != out.height
        || items.iter().any(|it| {
            matches!(
                it,
                PaintItem::BlendBegin { .. } | PaintItem::BackdropFilter { .. }
            )
        })
    {
        execute_band(items, fonts, out, dx, dy);
        return;
    }

    let stripes = parallelism.clamp(2, MAX_WORKERS);
    execute_band_stripes(items, fonts, out, dx, dy, stripes);
}

fn execute_band_stripes(
    items: &[PaintItem],
    fonts: &FontBook,
    out: &mut Canvas,
    dx: f32,
    dy: f32,
    stripes: usize,
) {
    let width = out.width;
    let height = out.height;
    let stride = width * 4;
    let base_rows = height / stripes;
    let extra = height % stripes;
    let initial_clip = &out.clip;
    let initial_xf = &out.xf_stack;

    let mut rem: &mut [u8] = &mut out.data;
    let mut slices: Vec<(usize, usize, &mut [u8])> = Vec::with_capacity(stripes);
    let mut y = 0usize;
    for i in 0..stripes {
        let rows = base_rows + usize::from(i < extra);
        let (head, tail) = rem.split_at_mut(rows * stride);
        slices.push((y, y + rows, head));
        y += rows;
        rem = tail;
    }

    let mut iter = slices.into_iter();
    let Some(first) = iter.next() else {
        return;
    };

    std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(stripes.saturating_sub(1));
        for (y0, y1, slice) in iter {
            handles.push(s.spawn(move || {
                let buf = take_stripe_buf(slice);
                let mut stripe = Canvas::new_stripe(
                    width,
                    height,
                    y0,
                    y1,
                    buf,
                    initial_clip.clone(),
                    initial_xf.clone(),
                );
                execute_band(items, fonts, &mut stripe, dx, dy);
                slice.copy_from_slice(&stripe.data);
                return_stripe_buf(stripe.data);
            }));
        }

        // Caller thread executes stripe 0 directly (warm text/glyph TLS).
        let (y0, y1, slice0) = first;
        let buf0 = take_stripe_buf(slice0);
        let mut stripe0 = Canvas::new_stripe(
            width,
            height,
            y0,
            y1,
            buf0,
            initial_clip.clone(),
            initial_xf.clone(),
        );
        execute_band(items, fonts, &mut stripe0, dx, dy);
        slice0.copy_from_slice(&stripe0.data);
        return_stripe_buf(stripe0.data);

        for h in handles {
            if let Err(payload) = h.join() {
                std::panic::resume_unwind(payload);
            }
        }
    });
}

/// Map `inputs` in parallel across up to 4 scoped threads (including the caller
/// thread), preserving exact input order. Runs sequentially when
/// `inputs.len() <= 1` or only 1 hardware thread is available.
pub fn parallel_map_ordered<I, O, F>(inputs: Vec<I>, f: F) -> Vec<O>
where
    I: Send,
    O: Send,
    F: Fn(I) -> O + Sync,
{
    let n = inputs.len();
    let threads = worker_count().min(n);
    if threads <= 1 {
        return inputs.into_iter().map(f).collect();
    }

    let queue = Mutex::new(inputs.into_iter().enumerate());
    let f_ref = &f;
    let queue_ref = &queue;
    let mut indexed: Vec<(usize, O)> = Vec::with_capacity(n);

    std::thread::scope(|s| {
        let mut handles = Vec::with_capacity(threads - 1);
        for _ in 1..threads {
            handles.push(s.spawn(move || {
                let mut local = Vec::new();
                while let Some((idx, item)) =
                    queue_ref.lock().unwrap_or_else(|e| e.into_inner()).next()
                {
                    local.push((idx, f_ref(item)));
                }
                local
            }));
        }

        // Caller thread participates as worker 0.
        while let Some((idx, item)) = queue_ref.lock().unwrap_or_else(|e| e.into_inner()).next() {
            indexed.push((idx, f_ref(item)));
        }

        for h in handles {
            match h.join() {
                Ok(local) => indexed.extend(local),
                Err(payload) => std::panic::resume_unwind(payload),
            }
        }
    });

    indexed.sort_unstable_by_key(|(idx, _)| *idx);
    indexed.into_iter().map(|(_, out)| out).collect()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::Rect;
    use crate::image::DecodedImage;
    use crate::svg::{SvgOp, SvgRender};
    use diting_css::{MixBlendMode, TextDecorations, WhiteSpace};

    fn sample_items() -> Vec<PaintItem> {
        // Scaled mixed-alpha image + 1:1 opaque image.
        let mut img_rgba = vec![0u8; 40 * 30 * 4];
        for y in 0..30usize {
            for x in 0..40usize {
                let i = (y * 40 + x) * 4;
                img_rgba[i] = (x * 6) as u8;
                img_rgba[i + 1] = (y * 8) as u8;
                img_rgba[i + 2] = 190;
                img_rgba[i + 3] = if (x + y) % 7 == 0 { 160 } else { 255 };
            }
        }
        let img_scaled = DecodedImage::new(40, 30, img_rgba);
        let img_1to1 = DecodedImage::new(
            64,
            48,
            (0..64 * 48)
                .flat_map(|i| [(i * 5) as u8, (i * 11) as u8, (i * 3) as u8, 255])
                .collect(),
        );
        let svg = Arc::new(SvgRender {
            view_box: Some((0.0, 0.0, 24.0, 24.0)),
            ops: vec![
                SvgOp::Fill {
                    polys: vec![vec![(2.0, 2.0), (22.0, 2.0), (12.0, 22.0)]],
                    color: [240, 80, 40, 255],
                },
                SvgOp::Stroke {
                    poly: vec![(3.0, 20.0), (21.0, 20.0)],
                    closed: false,
                    width: 2.0,
                    dash: None,
                    dash_offset: None,
                    color: [20, 40, 120, 255],
                },
            ],
            ..Default::default()
        });

        vec![
            // Full-card rounded box shadow (spans across all stripes).
            PaintItem::BoxShadow {
                rect: Rect {
                    x: 24.0,
                    y: 20.0,
                    width: 352.0,
                    height: 220.0,
                },
                color: [10, 20, 40, 120],
                radii: [(24.0, 24.0); 4],
                dx: 4.0,
                dy: 8.0,
                blur: 16.0,
                spread: 2.0,
                inset: false,
            },
            // Rounded background crossing stripe boundaries (including fractional .5 y).
            PaintItem::Bg {
                rect: Rect {
                    x: 24.0,
                    y: 20.5,
                    width: 352.0,
                    height: 220.0,
                },
                color: [250, 248, 242, 255],
                radius: 24.0,
            },
            // Asymmetric corner background.
            PaintItem::BgCorner {
                rect: Rect {
                    x: 40.0,
                    y: 45.0,
                    width: 140.0,
                    height: 170.0,
                },
                color: [220, 235, 255, 220],
                radii: [(20.0, 12.0), (10.0, 24.0), (18.0, 18.0), (8.0, 14.0)],
            },
            // Diagonal gradient with rounded corners across stripes.
            PaintItem::BgGradient {
                rect: Rect {
                    x: 200.0,
                    y: 35.0,
                    width: 160.0,
                    height: 190.0,
                },
                stops: vec![
                    (0.0, [255, 90, 90, 230]),
                    (0.5, [90, 210, 130, 200]),
                    (1.0, [70, 100, 250, 255]),
                ],
                css_deg: 135.0,
                radii: [(16.0, 16.0); 4],
            },
            // ClipRounded crossing all 4 stripes (must NOT put corners at stripe seams!).
            PaintItem::ClipRounded {
                rect: Rect {
                    x: 32.0,
                    y: 28.0,
                    width: 336.0,
                    height: 204.0,
                },
                radii: [(22.0, 22.0); 4],
            },
            // Scaled image spanning across stripe boundaries inside ClipRounded.
            PaintItem::Image {
                rect: Rect {
                    x: 48.0,
                    y: 38.0,
                    width: 150.0,
                    height: 185.0,
                },
                paint_rect: Rect {
                    x: 48.0,
                    y: 38.0,
                    width: 150.0,
                    height: 185.0,
                },
                image: img_scaled,
                alpha: 0.9,
            },
            // 1:1 image crossing stripe boundary.
            PaintItem::Image {
                rect: Rect {
                    x: 220.0,
                    y: 110.0,
                    width: 64.0,
                    height: 48.0,
                },
                paint_rect: Rect {
                    x: 220.0,
                    y: 110.0,
                    width: 64.0,
                    height: 48.0,
                },
                image: img_1to1,
                alpha: 1.0,
            },
            // Plain rect Clip nested inside ClipRounded.
            PaintItem::Clip {
                rect: Rect {
                    x: 60.0,
                    y: 60.0,
                    width: 280.0,
                    height: 150.0,
                },
            },
            // SVG spanning stripe seam.
            PaintItem::Svg {
                rect: Rect {
                    x: 285.0,
                    y: 108.0,
                    width: 48.0,
                    height: 48.0,
                },
                render: svg,
                alpha: 1.0,
            },
            // Text crossing stripe seam.
            PaintItem::Text {
                text: "Stripe parallel rendering verification text across multiple lines".into(),
                font_size: 18.0,
                bold: true,
                color: [20, 25, 35, 255],
                line_height: 24.0,
                x: 68.0,
                y: 112.0,
                wrap_at: 210.0,
                gradient: None,
                decorations: TextDecorations::default(),
                mono: false,
                word_spacing: 0.0,
                truncate_at: None,
                tokens: None,
                ws: WhiteSpace::Normal,
                text_shadow: None,
                small_caps: false,
                han: None,
                last_line_align: None,
                src: None,
            },
            PaintItem::PopClip,
            PaintItem::PopClip,
            // Rounded border crossing stripe boundaries.
            PaintItem::Border {
                rect: Rect {
                    x: 24.0,
                    y: 20.0,
                    width: 352.0,
                    height: 220.0,
                },
                widths: [3.0, 3.0, 3.0, 3.0],
                color: [45, 70, 120, 255],
                radii: [(24.0, 24.0); 4],
            },
            // Rotated SetXf bracket crossing stripe boundary.
            PaintItem::SetXf {
                xf: [0.9659, 0.2588, -0.2588, 0.9659, 240.0, 95.0],
            },
            PaintItem::Bg {
                rect: Rect {
                    x: -30.0,
                    y: -25.0,
                    width: 80.0,
                    height: 60.0,
                },
                color: [190, 40, 160, 180],
                radius: 8.0,
            },
            PaintItem::ClearXf,
        ]
    }

    #[test]
    fn execute_band_parallel_matches_serial_byte_for_byte() {
        let fonts = crate::diting_fonts::font_book();
        let items = sample_items();

        // 400 × 260 = 104,000 px (>= 96,000 px threshold, height >= 128).
        for (dx, dy) in [(0.0f32, 0.0f32), (3.5, 11.5)] {
            let mut serial = Canvas::new_filled(400, 260, [235, 238, 244, 255]);
            let mut parallel = Canvas::new_filled(400, 260, [235, 238, 244, 255]);
            execute_band(&items, &fonts, &mut serial, dx, dy);
            execute_band_parallel(&items, &fonts, &mut parallel, dx, dy);
            assert_eq!(
                parallel.data, serial.data,
                "execute_band_parallel must match execute_band byte-for-byte (dx={dx}, dy={dy})"
            );

            // Also explicitly test 4-stripe split directly (covers 1-core CI boxes too).
            let mut forced = Canvas::new_filled(400, 260, [235, 238, 244, 255]);
            execute_band_stripes(&items, &fonts, &mut forced, dx, dy, 4);
            assert_eq!(
                forced.data, serial.data,
                "4-stripe execute_band_stripes must match serial byte-for-byte (dx={dx}, dy={dy})"
            );
        }

        // Fallback path when BlendBegin / BackdropFilter is present.
        let mut with_blend = items;
        with_blend.push(PaintItem::BlendBegin {
            mode: MixBlendMode::Multiply,
        });
        with_blend.push(PaintItem::Bg {
            rect: Rect {
                x: 80.0,
                y: 80.0,
                width: 200.0,
                height: 120.0,
            },
            color: [200, 180, 100, 200],
            radius: 12.0,
        });
        with_blend.push(PaintItem::BlendEnd);
        let mut serial_b = Canvas::new_filled(400, 260, [235, 238, 244, 255]);
        let mut parallel_b = Canvas::new_filled(400, 260, [235, 238, 244, 255]);
        execute_band(&with_blend, &fonts, &mut serial_b, 0.0, 0.0);
        execute_band_parallel(&with_blend, &fonts, &mut parallel_b, 0.0, 0.0);
        assert_eq!(
            parallel_b.data, serial_b.data,
            "blend fallback byte-for-byte"
        );
    }

    #[test]
    fn parallel_map_ordered_preserves_order_and_handles_edge_cases() {
        assert_eq!(parallel_map_ordered(Vec::<usize>::new(), |x| x * 2), vec![]);
        assert_eq!(parallel_map_ordered(vec![7usize], |x| x * 3), vec![21]);
        let inputs: Vec<usize> = (0..25).collect();
        let got = parallel_map_ordered(inputs.clone(), |x| format!("item-{x}-{}", x * x));
        let want: Vec<String> = inputs
            .into_iter()
            .map(|x| format!("item-{x}-{}", x * x))
            .collect();
        assert_eq!(got, want);
    }
}

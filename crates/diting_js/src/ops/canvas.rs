//! (#117) Canvas fingerprint realism. The JS side's 2D simulation draws
//! into a plain RGBA buffer; the ops here give it the outputs Chrome
//! derives from the same buffer — real, decodable PNG/JPEG (`toDataURL`,
//! backed by the shared `diting_imgcodec` leaf crate) and (behind `screenshot`,
//! where the swash font stack lives) real glyph rasters for `fillText`.

#[cfg(feature = "screenshot")]
use super::SharedState;
#[cfg(feature = "screenshot")]
use diting_dom::NodeId;
use diting_ops::diting_op;
#[cfg(feature = "screenshot")]
use diting_runtime::state::OpState;

/// Cap canvas export/snapshot geometry so a hostile page cannot trigger multi-GB
/// RGBA / PNG / JPEG / text raster allocations on the single-threaded isolate.
const MAX_CANVAS_DIM: u32 = 16_384;
const MAX_CANVAS_PIXELS: usize = 64 * 1024 * 1024;
#[cfg(feature = "screenshot")]
const MAX_CANVAS_STORE_COUNT: usize = 128;
#[cfg(feature = "screenshot")]
const MAX_CANVAS_STORE_TOTAL_BYTES: usize = 128 * 1024 * 1024;
#[cfg(feature = "screenshot")]
const MAX_CANVAS_TEXT_CHARS: usize = 1_024;

fn validate_canvas_rgba(
    width: u32,
    height: u32,
    rgba: &[u8],
    dim_kind: &str,
) -> Result<(), String> {
    if width == 0 || height == 0 || width > MAX_CANVAS_DIM || height > MAX_CANVAS_DIM {
        return Err(format!("invalid {dim_kind} dimensions: {width}x{height}"));
    }
    let Some(pixels) = (width as usize).checked_mul(height as usize) else {
        return Err(format!("canvas dimensions overflow: {width}x{height}"));
    };
    if pixels > MAX_CANVAS_PIXELS {
        return Err(format!(
            "canvas pixel count exceeds limit: {width}x{height}"
        ));
    }
    let Some(expect) = pixels.checked_mul(4) else {
        return Err(format!("canvas dimensions overflow: {width}x{height}"));
    };
    if rgba.len() != expect {
        return Err(format!(
            "canvas buffer is {len} bytes, expected {expect} for {width}x{height}",
            len = rgba.len()
        ));
    }
    Ok(())
}

/// Encode a `width × height` RGBA8 buffer as a real PNG via the shared
/// `diting_imgcodec::encode_png_rgba` encoder.
pub(crate) fn canvas_png_encode(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    validate_canvas_rgba(width, height, rgba, "canvas")?;
    diting_imgcodec::encode_png_rgba(width, height, rgba)
}

#[diting_op]
#[buffer]
pub(crate) fn op_canvas_png(
    width: u32,
    height: u32,
    #[buffer] rgba: &[u8],
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    canvas_png_encode(width, height, rgba).map_err(diting_runtime::JsErrorBox::generic)
}

/// Encode a `width × height` RGBA8 buffer as a baseline 4:2:0 JPEG via the
/// shared `diting_imgcodec::encode_jpeg_rgba_420` encoder (quality 0.0–1.0,
/// anything else → the 0.92 spec default).
pub(crate) fn canvas_jpeg_encode(
    width: u32,
    height: u32,
    rgba: &[u8],
    quality: f64,
) -> Result<Vec<u8>, String> {
    validate_canvas_rgba(width, height, rgba, "jpeg")?;
    // Out-of-range/non-number quality is IGNORED per spec → default 0.92.
    let q100 = if quality.is_finite() && (0.0..=1.0).contains(&quality) {
        ((quality * 100.0).round() as u32).clamp(1, 100) as u8
    } else {
        92
    };
    diting_imgcodec::encode_jpeg_rgba_420(width, height, rgba, q100).map_err(|e| e.to_string())
}

#[diting_op]
#[buffer]
pub(crate) fn op_canvas_jpeg(
    width: u32,
    height: u32,
    #[buffer] rgba: &[u8],
    quality: f64,
) -> Result<Vec<u8>, diting_runtime::JsErrorBox> {
    canvas_jpeg_encode(width, height, rgba, quality).map_err(diting_runtime::JsErrorBox::generic)
}

/// Snapshot one canvas's 2D buffer into the page's canvas bitmap table
/// (#210) so the render path can paint it. Called by the realm's flush
/// helper before a render; returns true when the pixels changed. A change
/// is a paint-only invalidation: geometry never moves, but the collected
/// items and the damage signature must move (`drop_paint_only` covers
/// both), so a canvas that just drew reaches the next frame instead of a
/// cached empty box.
#[cfg(feature = "screenshot")]
#[diting_op]
pub(crate) fn op_canvas_store(
    state: &OpState,
    nid: u32,
    width: u32,
    height: u32,
    #[buffer] rgba: &[u8],
) -> bool {
    use diting_layout::DecodedImage;
    if width == 0 || height == 0 || width > MAX_CANVAS_DIM || height > MAX_CANVAS_DIM {
        return false;
    }
    let Some(pixels) = (width as usize).checked_mul(height as usize) else {
        return false;
    };
    if pixels > MAX_CANVAS_PIXELS {
        return false;
    }
    let Some(expected) = pixels.checked_mul(4) else {
        return false;
    };
    if rgba.len() != expected || expected > MAX_CANVAS_STORE_TOTAL_BYTES {
        return false;
    }
    let gs = state.borrow::<SharedState>().clone();
    let g = gs.borrow_mut();
    let id = NodeId::new(nid);
    let mut map = g.canvas_images.borrow_mut();
    if let Some(prev) = map.get(&id)
        && prev.width == width
        && prev.height == height
        && prev.rgba.as_slice() == rgba
    {
        return false;
    }
    if let Some(dom) = g.dom.as_ref()
        && !map.is_empty()
    {
        map.retain(|&cnid, _| cnid == id || dom.with_node(cnid, |_| ()).is_some());
    }
    if !map.contains_key(&id) && map.len() >= MAX_CANVAS_STORE_COUNT {
        return false;
    }
    let prev_bytes = map.get(&id).map(|img| img.rgba.len()).unwrap_or(0);
    let total_bytes: usize = map
        .values()
        .fold(0usize, |acc, img| acc.saturating_add(img.rgba.len()));
    if total_bytes
        .saturating_sub(prev_bytes)
        .saturating_add(expected)
        > MAX_CANVAS_STORE_TOTAL_BYTES
    {
        return false;
    }
    let can_update_existing = map
        .get(&id)
        .is_some_and(|prev| prev.width == width && prev.height == height);
    drop(map);
    // Drop cached PaintItem::Image references BEFORE attempting in-place update
    // so `prev.rgba` drops to strong_count == 1 and reuses its backing Vec<u8>
    // with zero musl mmap/munmap page-fault churn on animation frames.
    let is_main = g.dom.as_ref().is_none_or(|d| d.is_connected(id));
    g.drop_canvas_paint(is_main);
    let mut map = g.canvas_images.borrow_mut();
    if !(can_update_existing
        && map
            .get_mut(&id)
            .is_some_and(|prev| prev.try_update_in_place(width, height, rgba)))
    {
        map.insert(id, DecodedImage::new(width, height, rgba.to_vec()));
    }
    true
}

/// Register or bump a GPU-resident Canvas 2D backing texture without copying
/// multi-megabyte RGBA8 buffers across V8 / CPU RAM.
#[cfg(feature = "gpu")]
#[diting_op]
pub(crate) fn op_canvas_gpu_store(
    state: &OpState,
    nid: u32,
    width: u32,
    height: u32,
    gpu_canvas_id: f64,
) -> bool {
    use diting_layout::DecodedImage;
    if width == 0
        || height == 0
        || width > MAX_CANVAS_DIM
        || height > MAX_CANVAS_DIM
        || !gpu_canvas_id.is_finite()
        || gpu_canvas_id < 1.0
    {
        return false;
    }
    let Some(pixels) = (width as usize).checked_mul(height as usize) else {
        return false;
    };
    if pixels > MAX_CANVAS_PIXELS {
        return false;
    }
    let gid = gpu_canvas_id as u64;
    let gs = state.borrow::<SharedState>().clone();
    let g = gs.borrow_mut();
    let id = NodeId::new(nid);
    let mut map = g.canvas_images.borrow_mut();
    if let Some(dom) = g.dom.as_ref()
        && !map.is_empty()
    {
        map.retain(|&cnid, _| cnid == id || dom.with_node(cnid, |_| ()).is_some());
    }
    if !map.contains_key(&id) && map.len() >= MAX_CANVAS_STORE_COUNT {
        return false;
    }
    let can_bump = map.get(&id).is_some_and(|prev| {
        prev.width == width && prev.height == height && prev.gpu_canvas_id() == Some(gid)
    });
    drop(map);
    let is_main = g.dom.as_ref().is_none_or(|d| d.is_connected(id));
    g.drop_canvas_paint(is_main);
    let mut map = g.canvas_images.borrow_mut();
    if !(can_bump
        && map
            .get_mut(&id)
            .is_some_and(|prev| prev.try_bump_gpu_canvas(width, height, gid)))
    {
        map.insert(id, DecodedImage::new_gpu_canvas(width, height, gid));
    }
    true
}

/// Host bridge registered into `diting_webidl::webidl::register_canvas_gpu_host`
/// so `CanvasRenderingContext2D` executes batched draws directly in VRAM.
#[cfg(feature = "gpu")]
pub(crate) fn canvas_gpu_host() -> diting_webidl::webidl::CanvasGpuHost {
    fn is_available() -> bool {
        diting_gpu::gpu_enabled_nonblocking()
    }
    fn is_ready() -> bool {
        diting_gpu::gpu_is_initialized()
    }
    fn execute(
        canvas_id: u64,
        width: u32,
        height: u32,
        ops: &[diting_webidl::webidl::Canvas2dGpuOp],
    ) -> bool {
        use diting_webidl::webidl::Canvas2dGpuOp as Src;
        let cmds: Vec<diting_gpu::Canvas2dCmd> = ops
            .iter()
            .map(|op| match op {
                Src::ClearAll => diting_gpu::Canvas2dCmd::ClearAll,
                Src::ClearRect { x, y, w, h } => diting_gpu::Canvas2dCmd::ClearRect {
                    x: *x,
                    y: *y,
                    w: *w,
                    h: *h,
                },
                Src::FillRect {
                    x,
                    y,
                    w,
                    h,
                    color,
                    xf,
                } => diting_gpu::Canvas2dCmd::FillRect {
                    x: *x,
                    y: *y,
                    w: *w,
                    h: *h,
                    color: *color,
                    xf: *xf,
                },
                Src::FillRounded {
                    x,
                    y,
                    w,
                    h,
                    rx,
                    ry,
                    color,
                    xf,
                } => diting_gpu::Canvas2dCmd::FillRounded {
                    x: *x,
                    y: *y,
                    w: *w,
                    h: *h,
                    rx: *rx,
                    ry: *ry,
                    color: *color,
                    xf: *xf,
                },
                Src::StrokeRect {
                    x,
                    y,
                    w,
                    h,
                    line_width,
                    color,
                    xf,
                } => diting_gpu::Canvas2dCmd::StrokeRect {
                    x: *x,
                    y: *y,
                    w: *w,
                    h: *h,
                    line_width: *line_width,
                    color: *color,
                    xf: *xf,
                },
                Src::BlitRgba {
                    x,
                    y,
                    w,
                    h,
                    alpha,
                    premul,
                    rgba,
                } => diting_gpu::Canvas2dCmd::BlitRgba {
                    x: *x,
                    y: *y,
                    w: *w,
                    h: *h,
                    alpha: *alpha,
                    premul: *premul,
                    rgba: rgba.clone(),
                },
            })
            .collect();
        diting_gpu::canvas2d_execute(canvas_id, width, height, &cmds)
    }
    fn readback(canvas_id: u64) -> Option<(u32, u32, Vec<u8>)> {
        diting_gpu::canvas2d_readback(canvas_id)
    }
    fn destroy(canvas_id: u64) {
        diting_gpu::canvas2d_destroy(canvas_id);
    }
    diting_webidl::webidl::register_webgl_gpu_host(webgl_gpu_host());
    diting_webidl::webidl::CanvasGpuHost {
        is_available,
        is_ready,
        execute,
        readback,
        destroy,
    }
}

/// Host bridge registered into `diting_webidl::webidl::register_webgl_gpu_host`
/// so WebGL1/WebGL2 contexts execute real GLSL ES 3.00/1.00 shaders on hardware
/// GPU VRAM textures and composite zero-copy into the page compositor.
#[cfg(feature = "gpu")]
fn webgl_gpu_host() -> diting_webidl::webidl::WebGlGpuHost {
    use diting_webidl::webidl::{
        WebGlActiveInfo as SrcActive, WebGlAttribState as SrcAttrib, WebGlDrawState as SrcDraw,
        WebGlGpuCmd as SrcCmd, WebGlLinkResult as SrcLink, WebGlUniformValue as SrcUni,
        WebGlUnpackParams as SrcUnpack,
    };

    fn is_available() -> bool {
        diting_gpu::gpu_enabled_nonblocking()
    }

    fn link_program(
        ctx_id: u64,
        prog_id: u32,
        vs_src: &str,
        fs_src: &str,
        bound_attribs: &[(String, u32)],
    ) -> Option<SrcLink> {
        let mut map = diting_gpu::BoundAttribsMap::default();
        for (k, v) in bound_attribs {
            map.insert(k.clone(), *v);
        }
        let res = diting_gpu::webgl_link_program(ctx_id, prog_id, vs_src, fs_src, &map)?;
        Some(SrcLink {
            ok: res.ok,
            info_log: res.info_log,
            active_attribs: res
                .active_attribs
                .into_iter()
                .map(|a| SrcActive {
                    name: a.name,
                    size: a.size,
                    gl_type: a.gl_type,
                })
                .collect(),
            attrib_locations: res.attrib_locations,
            active_uniforms: res
                .active_uniforms
                .into_iter()
                .map(|u| SrcActive {
                    name: u.name,
                    size: u.size,
                    gl_type: u.gl_type,
                })
                .collect(),
            uniform_locations: res.uniform_locations,
        })
    }

    fn conv_unpack(u: SrcUnpack) -> diting_gpu::WebGlUnpackParams {
        diting_gpu::WebGlUnpackParams {
            flip_y: u.flip_y,
            premultiply_alpha: u.premultiply_alpha,
            alignment: u.alignment,
            row_length: u.row_length,
            skip_rows: u.skip_rows,
            skip_pixels: u.skip_pixels,
        }
    }

    fn conv_attrib(a: SrcAttrib) -> diting_gpu::WebGlAttribState {
        diting_gpu::WebGlAttribState {
            enabled: a.enabled,
            buf_id: a.buf_id,
            size: a.size,
            gl_type: a.gl_type,
            normalized: a.normalized,
            integer: a.integer,
            stride: a.stride,
            offset: a.offset,
            divisor: a.divisor,
            fallback_val: a.fallback_val,
        }
    }

    fn conv_draw_state(s: &SrcDraw) -> Box<diting_gpu::WebGlDrawState> {
        let attribs = std::array::from_fn(|i| conv_attrib(s.attribs[i]));
        Box::new(diting_gpu::WebGlDrawState {
            prog_id: s.prog_id,
            fbo_id: s.fbo_id,
            viewport: s.viewport,
            scissor_enabled: s.scissor_enabled,
            scissor: s.scissor,
            depth_test: s.depth_test,
            depth_mask: s.depth_mask,
            depth_func: s.depth_func,
            cull_enabled: s.cull_enabled,
            cull_face: s.cull_face,
            front_face: s.front_face,
            blend_enabled: s.blend_enabled,
            blend_src_rgb: s.blend_src_rgb,
            blend_dst_rgb: s.blend_dst_rgb,
            blend_src_alpha: s.blend_src_alpha,
            blend_dst_alpha: s.blend_dst_alpha,
            blend_eq_rgb: s.blend_eq_rgb,
            blend_eq_alpha: s.blend_eq_alpha,
            blend_color: s.blend_color,
            color_mask: s.color_mask,
            polygon_offset_fill: s.polygon_offset_fill,
            polygon_offset_factor: s.polygon_offset_factor,
            polygon_offset_units: s.polygon_offset_units,
            attribs,
            ebo_id: s.ebo_id,
            tex_units_2d: s.tex_units_2d,
            tex_units_cube: s.tex_units_cube,
        })
    }

    fn execute(ctx_id: u64, width: u32, height: u32, has_alpha: bool, cmds: &[SrcCmd]) -> bool {
        let mapped: Vec<diting_gpu::WebGlCmd> = cmds
            .iter()
            .map(|c| match c {
                SrcCmd::BufferData {
                    buf_id,
                    target,
                    data,
                } => diting_gpu::WebGlCmd::BufferData {
                    buf_id: *buf_id,
                    target: *target,
                    data: data.clone(),
                },
                SrcCmd::BufferSubData {
                    buf_id,
                    offset,
                    data,
                } => diting_gpu::WebGlCmd::BufferSubData {
                    buf_id: *buf_id,
                    offset: *offset,
                    data: data.clone(),
                },
                SrcCmd::DeleteBuffer { buf_id } => {
                    diting_gpu::WebGlCmd::DeleteBuffer { buf_id: *buf_id }
                }
                SrcCmd::TexImage2D {
                    tex_id,
                    target,
                    level,
                    internal_format,
                    width,
                    height,
                    format,
                    gl_type,
                    unpack,
                    pixels,
                } => diting_gpu::WebGlCmd::TexImage2D {
                    tex_id: *tex_id,
                    target: *target,
                    level: *level,
                    internal_format: *internal_format,
                    width: *width,
                    height: *height,
                    format: *format,
                    gl_type: *gl_type,
                    unpack: conv_unpack(*unpack),
                    pixels: pixels.clone(),
                },
                SrcCmd::TexSubImage2D {
                    tex_id,
                    target,
                    level,
                    x,
                    y,
                    width,
                    height,
                    format,
                    gl_type,
                    unpack,
                    pixels,
                } => diting_gpu::WebGlCmd::TexSubImage2D {
                    tex_id: *tex_id,
                    target: *target,
                    level: *level,
                    x: *x,
                    y: *y,
                    width: *width,
                    height: *height,
                    format: *format,
                    gl_type: *gl_type,
                    unpack: conv_unpack(*unpack),
                    pixels: pixels.clone(),
                },
                SrcCmd::TexStorage2D {
                    tex_id,
                    target,
                    levels,
                    internal_format,
                    width,
                    height,
                } => diting_gpu::WebGlCmd::TexStorage2D {
                    tex_id: *tex_id,
                    target: *target,
                    levels: *levels,
                    internal_format: *internal_format,
                    width: *width,
                    height: *height,
                },
                SrcCmd::TexParameter {
                    tex_id,
                    pname,
                    param,
                } => diting_gpu::WebGlCmd::TexParameter {
                    tex_id: *tex_id,
                    pname: *pname,
                    param: *param,
                },
                SrcCmd::GenerateMipmap { tex_id } => {
                    diting_gpu::WebGlCmd::GenerateMipmap { tex_id: *tex_id }
                }
                SrcCmd::DeleteTexture { tex_id } => {
                    diting_gpu::WebGlCmd::DeleteTexture { tex_id: *tex_id }
                }
                SrcCmd::RenderbufferStorage {
                    rb_id,
                    internal_format,
                    width,
                    height,
                } => diting_gpu::WebGlCmd::RenderbufferStorage {
                    rb_id: *rb_id,
                    internal_format: *internal_format,
                    width: *width,
                    height: *height,
                },
                SrcCmd::DeleteRenderbuffer { rb_id } => {
                    diting_gpu::WebGlCmd::DeleteRenderbuffer { rb_id: *rb_id }
                }
                SrcCmd::FramebufferTexture2D {
                    fbo_id,
                    attachment,
                    tex_id,
                    level,
                } => diting_gpu::WebGlCmd::FramebufferTexture2D {
                    fbo_id: *fbo_id,
                    attachment: *attachment,
                    tex_id: *tex_id,
                    level: *level,
                },
                SrcCmd::FramebufferRenderbuffer {
                    fbo_id,
                    attachment,
                    rb_id,
                } => diting_gpu::WebGlCmd::FramebufferRenderbuffer {
                    fbo_id: *fbo_id,
                    attachment: *attachment,
                    rb_id: *rb_id,
                },
                SrcCmd::DeleteFramebuffer { fbo_id } => {
                    diting_gpu::WebGlCmd::DeleteFramebuffer { fbo_id: *fbo_id }
                }
                SrcCmd::SetUniform {
                    prog_id,
                    uniform_id,
                    value,
                } => diting_gpu::WebGlCmd::SetUniform {
                    prog_id: *prog_id,
                    uniform_id: *uniform_id,
                    value: match value {
                        SrcUni::Floats { comps, data } => diting_gpu::WebGlUniformValue::Floats {
                            comps: *comps,
                            data: data.clone(),
                        },
                        SrcUni::Ints { comps, data } => diting_gpu::WebGlUniformValue::Ints {
                            comps: *comps,
                            data: data.clone(),
                        },
                        SrcUni::Uints { comps, data } => diting_gpu::WebGlUniformValue::Uints {
                            comps: *comps,
                            data: data.clone(),
                        },
                        SrcUni::Matrix {
                            dim,
                            transpose,
                            data,
                        } => diting_gpu::WebGlUniformValue::Matrix {
                            dim: *dim,
                            transpose: *transpose,
                            data: data.clone(),
                        },
                    },
                },
                SrcCmd::DeleteProgram { prog_id } => {
                    diting_gpu::WebGlCmd::DeleteProgram { prog_id: *prog_id }
                }
                SrcCmd::Clear {
                    fbo_id,
                    mask,
                    color,
                    depth,
                    stencil,
                    color_mask,
                    depth_mask,
                    scissor_enabled,
                    scissor,
                } => diting_gpu::WebGlCmd::Clear {
                    fbo_id: *fbo_id,
                    mask: *mask,
                    color: *color,
                    depth: *depth,
                    stencil: *stencil,
                    color_mask: *color_mask,
                    depth_mask: *depth_mask,
                    scissor_enabled: *scissor_enabled,
                    scissor: *scissor,
                },
                SrcCmd::DrawArrays {
                    state,
                    mode,
                    first,
                    count,
                    instance_count,
                } => diting_gpu::WebGlCmd::DrawArrays {
                    state: conv_draw_state(state),
                    mode: *mode,
                    first: *first,
                    count: *count,
                    instance_count: *instance_count,
                },
                SrcCmd::DrawElements {
                    state,
                    mode,
                    count,
                    index_type,
                    offset,
                    instance_count,
                } => diting_gpu::WebGlCmd::DrawElements {
                    state: conv_draw_state(state),
                    mode: *mode,
                    count: *count,
                    index_type: *index_type,
                    offset: *offset,
                    instance_count: *instance_count,
                },
            })
            .collect();
        diting_gpu::webgl_execute(ctx_id, width, height, has_alpha, &mapped)
    }

    fn readback(ctx_id: u64) -> Option<(u32, u32, Vec<u8>)> {
        diting_gpu::webgl_readback(ctx_id)
    }

    fn read_pixels(ctx_id: u64, fbo_id: u32) -> Option<(u32, u32, Vec<u8>)> {
        diting_gpu::webgl_read_pixels(ctx_id, fbo_id)
    }

    fn destroy(ctx_id: u64) {
        diting_gpu::webgl_destroy(ctx_id);
    }

    diting_webidl::webidl::WebGlGpuHost {
        is_available,
        link_program,
        execute,
        readback,
        read_pixels,
        destroy,
    }
}

/// If a CPU raster fallback is triggered on a page containing GPU-resident
/// `<canvas>` items (e.g. a sibling `mix-blend-mode` element), materialize
/// their pixels on demand so CPU painting stays 100% accurate.
#[cfg(feature = "gpu")]
pub(crate) fn materialize_gpu_canvas_items(
    items: &[diting_layout::PaintItem],
) -> Option<Vec<diting_layout::PaintItem>> {
    let needs = items.iter().any(|it| {
        matches!(
            it,
            diting_layout::PaintItem::Image { image, .. } if image.gpu_canvas_id().is_some()
        )
    });
    if !needs {
        return None;
    }
    let mut cache: std::collections::HashMap<u64, diting_layout::DecodedImage> =
        std::collections::HashMap::new();
    let out = items
        .iter()
        .map(|it| {
            if let diting_layout::PaintItem::Image {
                rect,
                paint_rect,
                image,
                alpha,
            } = it
                && let Some(gid) = image.gpu_canvas_id()
            {
                let cpu_img = cache
                    .entry(gid)
                    .or_insert_with(|| {
                        match diting_gpu::canvas2d_readback(gid)
                            .or_else(|| diting_gpu::webgl_readback(gid))
                        {
                            Some((w, h, rgba)) => diting_layout::DecodedImage::new(w, h, rgba),
                            None => image.clone(),
                        }
                    })
                    .clone();
                return diting_layout::PaintItem::Image {
                    rect: *rect,
                    paint_rect: *paint_rect,
                    image: cpu_img,
                    alpha: *alpha,
                };
            }
            it.clone()
        })
        .collect();
    Some(out)
}

/// A single-line swash raster for `fillText`: the same font book, shaper
/// and raster cache the page painter uses, sized to the canvas font's px.
/// `baseline` is the distance from the tile's top edge to the text
/// baseline; the canvas anchor (alphabetic/top/middle/…) derives its
/// placement from it. Gated on `screenshot` because that is where the
/// font stack lives; without it the JS side keeps its glyph fallback.
#[cfg(feature = "screenshot")]
pub(crate) struct CanvasTextTile {
    width: usize,
    height: usize,
    baseline: f32,
    /// RGBA8, row-major, straight alpha — `width * height * 4` bytes.
    data: Vec<u8>,
}

/// `{ width, height, baseline, data: Uint8Array }` — `_blitText` only
/// indexes `data`, so a typed array (one copy-free backing store) serves
/// where the serde path used to build a 4·w·h element JS Array.
#[cfg(feature = "screenshot")]
impl diting_runtime::op_glue::ToV8Object for CanvasTextTile {
    fn to_v8_object<'a, 'i>(
        self,
        scope: &mut v8::PinScope<'a, 'i>,
    ) -> Result<v8::Local<'a, v8::Value>, diting_runtime::op_glue::EncodeError> {
        use diting_runtime::op_glue::{EncodeError, RustToV8Fallible};
        let obj = v8::Object::new(scope);
        let data = self.data.to_v8_fallible(scope)?;
        let fields: [(&str, v8::Local<v8::Value>); 4] = [
            ("width", v8::Number::new(scope, self.width as f64).into()),
            ("height", v8::Number::new(scope, self.height as f64).into()),
            (
                "baseline",
                v8::Number::new(scope, f64::from(self.baseline)).into(),
            ),
            ("data", data),
        ];
        for (name, value) in fields {
            let key =
                v8::String::new(scope, name).ok_or(EncodeError("failed to allocate string"))?;
            obj.set(scope, key.into(), value)
                .ok_or(EncodeError("failed to build object"))?;
        }
        Ok(obj.into())
    }
}

#[cfg(feature = "screenshot")]
pub(crate) fn canvas_text_tile(
    text: &str,
    size: f64,
    bold: bool,
    mono: bool,
    rgba: [u8; 4],
) -> CanvasTextTile {
    if text.is_empty() || !size.is_finite() || size <= 0.0 {
        return CanvasTextTile {
            width: 0,
            height: 0,
            baseline: 0.0,
            data: Vec::new(),
        };
    }
    let px = size.clamp(1.0, 512.0) as f32;
    let capped_text = match text.char_indices().nth(MAX_CANVAS_TEXT_CHARS) {
        Some((idx, _)) => &text[..idx],
        None => text,
    };
    let book = diting_layout::diting_fonts::font_book();
    let raster = book.rasterize(capped_text, px, bold, rgba, px * 1.2, mono, None);
    CanvasTextTile {
        width: raster.width,
        height: raster.height,
        baseline: raster.baseline,
        data: raster.data.clone(),
    }
}

#[cfg(feature = "screenshot")]
#[diting_op]
#[object]
pub(crate) fn op_canvas_text(
    #[string] text: &str,
    size: f64,
    bold: bool,
    mono: bool,
    #[buffer] color: &[u8],
) -> Result<CanvasTextTile, diting_runtime::JsErrorBox> {
    let rgba = [
        color.first().copied().unwrap_or(0),
        color.get(1).copied().unwrap_or(0),
        color.get(2).copied().unwrap_or(0),
        color.get(3).copied().unwrap_or(255),
    ];
    Ok(canvas_text_tile(text, size, bold, mono, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Decode through the dev-dependency `diting_png` (the vendored codec,
    /// same crate the product links) as the oracle: the whole point of the
    /// encoder is that OTHER decoders accept it.
    fn decode(png: &[u8]) -> (u32, u32, Vec<u8>) {
        let mut dec = diting_png::Decoder::new(std::io::Cursor::new(png));
        dec.set_transformations(diting_png::Transformations::EXPAND);
        let mut reader = dec.read_info().expect("header parses");
        let mut buf = vec![0u8; reader.output_buffer_size().unwrap_or(0)];
        let info = reader.next_frame(&mut buf).expect("frame decodes");
        assert_eq!(info.color_type, diting_png::ColorType::Rgba);
        assert_eq!(info.bit_depth, diting_png::BitDepth::Eight);
        (info.width, info.height, buf)
    }

    #[test]
    fn canvas_png_round_trips_various_payloads() {
        let cases: Vec<(u32, u32, Vec<u8>)> = vec![
            // Uniform transparent page (the pristine-canvas case).
            (5, 3, vec![0u8; 5 * 3 * 4]),
            // One opaque pixel in a zero page.
            {
                let mut v = vec![0u8; 7 * 5 * 4];
                v[0] = 210;
                v[3] = 255;
                (7, 5, v)
            },
            // Text-like: two runs with a bright glyph band between them.
            {
                let w = 220u32;
                let h = 30u32;
                let mut v = vec![0u8; (w * h * 4) as usize];
                for y in 2..16 {
                    for x in 0..60 {
                        let i = ((y * w + x) * 4) as usize;
                        v[i] = 0x06;
                        v[i + 1] = 0x69;
                        v[i + 3] = 255;
                    }
                }
                (w, h, v)
            },
        ];
        for (w, h, rgba) in cases {
            let png = canvas_png_encode(w, h, &rgba).unwrap();
            let (dw, dh, dec) = decode(&png);
            assert_eq!((dw, dh), (w, h));
            assert_eq!(dec, rgba, "{w}x{h} round-trips");
        }
    }

    #[test]
    fn canvas_png_rejects_mismatched_buffer_lengths() {
        assert!(canvas_png_encode(4, 2, &[0u8; 7]).is_err());
        assert!(canvas_png_encode(0, 2, &[]).is_err());
    }

    #[test]
    fn canvas_png_compresses_runs() {
        // 26KB of transparent zeros must come out far smaller than raw —
        // fixed-Huffman with LZ77 turns runs into back-references.
        let png = canvas_png_encode(220, 30, &vec![0u8; 220 * 30 * 4]).unwrap();
        assert!(
            png.len() < 2048,
            "expected run compression, got {} bytes",
            png.len()
        );
    }

    #[test]
    fn canvas_jpeg_emits_valid_baseline_structure() {
        // Odd dims on both axes exercise MCU padding + chroma edge
        // replication; a gradient exercises real AC coefficients.
        let (w, h) = (137u32, 91u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                rgba[i] = (x * 255 / (w - 1)) as u8;
                rgba[i + 1] = (y * 255 / (h - 1)) as u8;
                rgba[i + 2] = 128;
                rgba[i + 3] = 255;
            }
        }
        let jpg = canvas_jpeg_encode(w, h, &rgba, 0.92).unwrap();
        assert_eq!(&jpg[0..2], &[0xFF, 0xD8], "SOI");
        assert_eq!(&jpg[jpg.len() - 2..], &[0xFF, 0xD9], "EOI");
        // Marker walk: everything between SOI and the entropy-coded scan.
        let mut i = 2usize;
        let mut seen = Vec::new();
        loop {
            assert_eq!(jpg[i], 0xFF, "marker prefix at {i}");
            let m = jpg[i + 1];
            if m == 0xDA {
                seen.push(m);
                break;
            }
            let len = u16::from_be_bytes([jpg[i + 2], jpg[i + 3]]) as usize;
            if m == 0xC0 {
                // SOF0: 8-bit, h, w, 3 comps, Y 2×2-sampled, chroma 1×1.
                assert_eq!(jpg[i + 4], 8);
                assert_eq!(u16::from_be_bytes([jpg[i + 5], jpg[i + 6]]), h as u16);
                assert_eq!(u16::from_be_bytes([jpg[i + 7], jpg[i + 8]]), w as u16);
                assert_eq!(jpg[i + 9], 3);
                assert_eq!(jpg[i + 11], 0x22);
            }
            seen.push(m);
            i += 2 + len;
        }
        assert_eq!(
            seen,
            vec![0xE0, 0xC0, 0xDB, 0xDB, 0xC4, 0xC4, 0xC4, 0xC4, 0xDA]
        );
        assert!(canvas_jpeg_encode(4, 2, &[0u8; 7], 0.92).is_err());
    }

    #[test]
    fn canvas_jpeg_quality_scales_output_size() {
        // Noisy pixels so quantization actually bites.
        let (w, h) = (64u32, 64u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        let mut seed = 0x2545F491u32;
        for px in rgba.as_chunks_mut::<4>().0 {
            seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
            px[0] = (seed >> 16) as u8;
            px[1] = (seed >> 8) as u8;
            px[2] = seed as u8;
            px[3] = 255;
        }
        let lo = canvas_jpeg_encode(w, h, &rgba, 0.05).unwrap();
        let hi = canvas_jpeg_encode(w, h, &rgba, 0.98).unwrap();
        assert!(
            lo.len() * 2 < hi.len(),
            "q=0.05 {} bytes vs q=0.98 {} bytes",
            lo.len(),
            hi.len()
        );
        assert_eq!(
            canvas_jpeg_encode(w, h, &rgba, f64::NAN).unwrap().len(),
            canvas_jpeg_encode(w, h, &rgba, 0.92).unwrap().len(),
            "non-number quality is ignored → 0.92 default"
        );
    }

    #[cfg(feature = "screenshot")]
    #[test]
    fn canvas_jpeg_round_trips_through_decode_jpeg() {
        let (w, h) = (137u32, 91u32);
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                rgba[i] = (x * 255 / (w - 1)) as u8;
                rgba[i + 1] = (y * 255 / (h - 1)) as u8;
                rgba[i + 2] = 128;
                rgba[i + 3] = 255;
            }
        }
        let jpg = canvas_jpeg_encode(w, h, &rgba, 0.95).unwrap();
        let img = diting_layout::image::decode_jpeg(&jpg).expect("decodes as JPEG");
        assert_eq!((img.width, img.height), (w, h));
        let bytes = img.rgba.as_slice();
        for y in 0..h as usize {
            for x in 0..w as usize {
                let s = (y * w as usize + x) * 4;
                for c in 0..3 {
                    let diff = (bytes[s + c] as i32 - rgba[s + c] as i32).abs();
                    assert!(
                        diff <= 32,
                        "px ({x},{y}) ch{c}: {} vs {}",
                        bytes[s + c],
                        rgba[s + c]
                    );
                }
            }
        }
    }

    #[cfg(feature = "screenshot")]
    #[test]
    fn canvas_text_rasterizes_nonempty_ink() {
        let tile = canvas_text_tile("mm", 14.0, false, false, [10, 20, 30, 255]);
        assert!(tile.width > 0 && tile.height > 0);
        assert_eq!(tile.data.len(), tile.width * tile.height * 4);
        let ink = tile
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 0)
            .count();
        assert!(ink > 0, "glyph raster carries coverage");
        let empty = canvas_text_tile("", 14.0, false, false, [0, 0, 0, 255]);
        assert_eq!((empty.width, empty.height), (0, 0));
    }

    #[test]
    fn round50_canvas_rejects_oversized_dims_and_jpeg_handles_max_contrast() {
        assert!(canvas_png_encode(MAX_CANVAS_DIM + 1, 1, &[]).is_err());
        assert!(canvas_jpeg_encode(MAX_CANVAS_DIM + 1, 1, &[], 0.92).is_err());
        // Maximum contrast 8x8 block at quality=1.0 must produce valid JPEG bytes.
        let mut rgba = vec![0u8; 16 * 8 * 4];
        for y in 0..8 {
            for x in 0..16 {
                let i = (y * 16 + x) * 4;
                let v = if x < 8 { 0 } else { 255 };
                rgba[i..i + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        let jpg = canvas_jpeg_encode(16, 8, &rgba, 1.0).unwrap();
        assert!(jpg.starts_with(&[0xFF, 0xD8]) && jpg.ends_with(&[0xFF, 0xD9]));
    }
}

//! Unit & real hardware Metal/Vulkan GPU integration tests for Diting's WebGL2
//! 3D backend, GLSL ES 3.00/1.00 compiler, and shader/pipeline cache.

use rustc_hash::FxHashMap;

use super::glsl_reflect::UniformTarget;
use super::glsl_rewrite::compile_webgl_program;
use super::types::{
    BoundAttribsMap, WebGlAttribState, WebGlCmd, WebGlDrawState, WebGlUniformValue,
    WebGlUnpackParams,
};
use crate::{webgl_cache_stats, webgl_destroy, webgl_execute, webgl_link_program, webgl_readback};

#[test]
fn glsl_rewrite_threejs_pbr_skinning_instancing_shadows() {
    let vs = r#"#version 300 es
        precision highp float;
        precision highp int;
        precision highp sampler2D;
        #define attribute in
        #define varying out
        #define texture2D texture
        #define USE_SKINNING
        #define USE_INSTANCING
        #define USE_SHADOWMAP
        #define NUM_DIR_LIGHT_SHADOWS 1
        #define saturate( a ) clamp( a, 0.0, 1.0 )

        uniform mat4 modelMatrix;
        uniform mat4 modelViewMatrix;
        uniform mat4 projectionMatrix;
        uniform mat3 normalMatrix;
        uniform bool isOrthographic;
        #ifdef USE_SKINNING
            uniform highp sampler2D boneTexture;
            attribute vec4 skinIndex;
            attribute vec4 skinWeight;
        #endif
        #ifdef USE_INSTANCING
            attribute mat4 instanceMatrix;
        #endif
        #if NUM_DIR_LIGHT_SHADOWS > 0
            uniform mat4 directionalShadowMatrix[ NUM_DIR_LIGHT_SHADOWS ];
            varying vec4 vDirectionalShadowCoord[ NUM_DIR_LIGHT_SHADOWS ];
        #endif
        attribute vec3 position;
        attribute vec3 normal;
        attribute vec2 uv;
        varying vec2 vUv;
        varying vec3 vNormal;

        #ifdef USE_SKINNING
        mat4 getBoneMatrix( const in float i ) {
            int size = textureSize( boneTexture, 0 ).x;
            int j = int( i ) * 4;
            int x = j % size;
            int y = j / size;
            vec4 v1 = texelFetch( boneTexture, ivec2( x, y ), 0 );
            vec4 v2 = texelFetch( boneTexture, ivec2( x + 1, y ), 0 );
            vec4 v3 = texelFetch( boneTexture, ivec2( x + 2, y ), 0 );
            vec4 v4 = texelFetch( boneTexture, ivec2( x + 3, y ), 0 );
            return mat4( v1, v2, v3, v4 );
        }
        #endif

        void main() {
            vUv = uv;
            vNormal = normalize( normalMatrix * normal );
            vec4 pos = vec4( position, 1.0 );
            #ifdef USE_SKINNING
                mat4 boneMat = getBoneMatrix( skinIndex.x ) * skinWeight.x;
                pos = boneMat * pos;
            #endif
            #ifdef USE_INSTANCING
                pos = instanceMatrix * pos;
            #endif
            vec4 wp = modelMatrix * pos;
            #if NUM_DIR_LIGHT_SHADOWS > 0
                vDirectionalShadowCoord[ 0 ] = directionalShadowMatrix[ 0 ] * wp;
            #endif
            float orthoBias = isOrthographic ? 0.0 : 0.001;
            gl_Position = projectionMatrix * modelViewMatrix * pos + vec4(0.0, 0.0, orthoBias, 0.0);
        }
    "#;

    let fs = r#"#version 300 es
        precision highp float;
        precision highp int;
        precision highp sampler2D;
        #define varying in
        layout(location = 0) out highp vec4 pc_fragColor;
        #define gl_FragColor pc_fragColor
        #define texture2D texture
        #define NUM_DIR_LIGHTS 2
        #define NUM_DIR_LIGHT_SHADOWS 1
        #define saturate( a ) clamp( a, 0.0, 1.0 )

        struct DirectionalLight {
            vec3 direction;
            vec3 color;
        };
        struct DirectionalLightShadow {
            float shadowIntensity;
            float shadowBias;
            float shadowNormalBias;
            float shadowRadius;
            vec2 shadowMapSize;
        };

        uniform vec3 diffuse;
        uniform float opacity;
        uniform sampler2D map;
        #if NUM_DIR_LIGHTS > 0
            uniform DirectionalLight directionalLights[ NUM_DIR_LIGHTS ];
        #endif
        #if NUM_DIR_LIGHT_SHADOWS > 0
            uniform sampler2D directionalShadowMap[ NUM_DIR_LIGHT_SHADOWS ];
            uniform DirectionalLightShadow directionalLightShadows[ NUM_DIR_LIGHT_SHADOWS ];
            varying vec4 vDirectionalShadowCoord[ NUM_DIR_LIGHT_SHADOWS ];
        #endif
        varying vec2 vUv;
        varying vec3 vNormal;

        float texture2DCompare( sampler2D depths, vec2 uv, float compare ) {
            vec4 c = texture2D( depths, uv );
            return step( compare, c.r );
        }

        float getShadow( sampler2D shadowMap, vec2 shadowMapSize, float shadowBias, vec4 shadowCoord ) {
            vec3 sc = shadowCoord.xyz / shadowCoord.w;
            return texture2DCompare( shadowMap, sc.xy, sc.z + shadowBias );
        }

        void main() {
            vec4 tex = texture2D( map, vUv );
            vec3 n = normalize( vNormal );
            vec3 col = diffuse * tex.rgb * 0.2;
            float sh = getShadow( directionalShadowMap[ 0 ], directionalLightShadows[ 0 ].shadowMapSize, directionalLightShadows[ 0 ].shadowBias, vDirectionalShadowCoord[ 0 ] );
            float ndl0 = saturate( dot( n, directionalLights[ 0 ].direction ) );
            float ndl1 = saturate( dot( n, directionalLights[ 1 ].direction ) );
            col += diffuse * directionalLights[ 0 ].color * ndl0 * sh;
            col += diffuse * directionalLights[ 1 ].color * ndl1;
            gl_FragColor = vec4( col, opacity );
        }
    "#;

    let compiled =
        compile_webgl_program(vs, fs, &FxHashMap::default()).expect("Three.js shader compiles");
    let refl = &compiled.reflection;

    // 1. Check `instanceMatrix` consumes 4 consecutive vertex locations.
    let im_loc = *refl
        .attrib_locations
        .get("instanceMatrix")
        .expect("instanceMatrix");
    let pos_loc = *refl.attrib_locations.get("position").expect("position");
    assert!(
        pos_loc < im_loc || pos_loc >= im_loc + 4,
        "position loc {pos_loc} must not overlap instanceMatrix {im_loc}..{}",
        im_loc + 4
    );

    // 2. Check `boneTexture` is detected as texelFetch-only (no filtering sampler binding!).
    let bone_spec = refl
        .samplers
        .iter()
        .find(|s| s.name == "boneTexture")
        .expect("boneTexture sampler spec");
    assert!(
        bone_spec.samp_binding.is_none(),
        "boneTexture is texelFetch-only and must not require a filtering sampler"
    );

    // 3. Check `directionalShadowMap[0]` and `map` HAVE filtering sampler bindings.
    let sh_spec = refl
        .samplers
        .iter()
        .find(|s| s.name == "directionalShadowMap_0")
        .expect("directionalShadowMap_0 spec");
    assert!(sh_spec.samp_binding.is_some());
    assert!(
        refl.active_uniforms
            .iter()
            .any(|u| u.name == "directionalShadowMap[0]" && u.size == 1),
        "Three.js PureArrayUniform requires `[0]` suffix on sampler arrays"
    );

    // 4. Check struct array leaf reflection + exact std140 offsets.
    let d0_dir = refl
        .uniform_lookup
        .get("directionalLights[0].direction")
        .copied()
        .expect("directionalLights[0].direction");
    let d0_col = refl
        .uniform_lookup
        .get("directionalLights[0].color")
        .copied()
        .expect("directionalLights[0].color");
    let d1_dir = refl
        .uniform_lookup
        .get("directionalLights[1].direction")
        .copied()
        .expect("directionalLights[1].direction");
    let fs_off = |id: u32| match refl.uniform_slots[id as usize] {
        UniformTarget::Ubo { fs_offset, .. } => fs_offset.unwrap(),
        _ => panic!("expected UBO"),
    };
    assert_eq!(fs_off(d0_col) - fs_off(d0_dir), 16, "vec3 std140 align 16");
    assert_eq!(
        fs_off(d1_dir) - fs_off(d0_dir),
        32,
        "DirectionalLight struct stride 32 in std140"
    );

    // 5. Check `normalMatrix` mat3 has column matrix_stride = 16.
    let nm_id = *refl
        .uniform_lookup
        .get("normalMatrix")
        .expect("normalMatrix");
    match refl.uniform_slots[nm_id as usize] {
        UniformTarget::Ubo {
            vs_offset,
            matrix_stride,
            ..
        } => {
            assert!(vs_offset.is_some());
            assert_eq!(matrix_stride, 16);
        }
        _ => panic!("normalMatrix must be UBO"),
    }

    // 6. Check `isOrthographic` bool is reflected with `is_bool == true`.
    let ortho_id = *refl
        .uniform_lookup
        .get("isOrthographic")
        .expect("isOrthographic");
    match refl.uniform_slots[ortho_id as usize] {
        UniformTarget::Ubo { is_bool, .. } => assert!(is_bool),
        _ => panic!("isOrthographic must be UBO"),
    }
}

#[test]
fn glsl_es100_compat_attribute_varying_gl_fragcolor() {
    let vs = r#"
        attribute vec2 aPos;
        attribute vec3 aCol;
        varying vec3 vCol;
        void main() {
            vCol = aCol;
            gl_Position = vec4(aPos, 0.0, 1.0);
        }
    "#;
    let fs = r#"
        precision mediump float;
        varying vec3 vCol;
        void main() {
            gl_FragColor = vec4(vCol, 1.0);
        }
    "#;
    let compiled = compile_webgl_program(vs, fs, &FxHashMap::default()).expect("ES100 compiles");
    assert_eq!(compiled.reflection.active_attribs.len(), 2);
}

#[test]
fn gpu_webgl_3d_depth_texture_instancing_fbo_and_pipeline_cache() {
    if !crate::gpu_info().available {
        return;
    }

    let ctx_id = 0x7000_0001u64;
    let w = 64u32;
    let h = 64u32;

    // --- 1. Colored + Depth-tested + Instanced program ---
    let vs_inst = r#"#version 300 es
        in vec3 aPos;
        in vec4 aSkinIdx;
        in mat4 aInstMat;
        uniform sampler2D uBoneTex;
        uniform vec3 uColor;
        out vec3 vColor;
        void main() {
            vec4 b0 = texelFetch(uBoneTex, ivec2(int(aSkinIdx.x), 0), 0);
            vColor = uColor * b0.rgb;
            gl_Position = aInstMat * vec4(aPos, 1.0);
        }
    "#;
    let fs_inst = r#"#version 300 es
        precision highp float;
        in vec3 vColor;
        out vec4 fragColor;
        void main() {
            fragColor = vec4(vColor, 1.0);
        }
    "#;

    let link = webgl_link_program(ctx_id, 1, vs_inst, fs_inst, &BoundAttribsMap::default())
        .expect("GPU available");
    assert!(link.ok, "link failed: {}", link.info_log);

    // Re-link identical shader on program 2 -> must hit shader cache!
    let stats_before_relink = webgl_cache_stats();
    let link2 = webgl_link_program(ctx_id, 2, vs_inst, fs_inst, &BoundAttribsMap::default())
        .expect("GPU available");
    assert!(link2.ok);
    let stats_after_relink = webgl_cache_stats();
    assert!(
        stats_after_relink.shader_hits > stats_before_relink.shader_hits,
        "identical shader link must hit ShaderCache"
    );

    let loc_pos = link
        .attrib_locations
        .iter()
        .find(|(n, _)| n == "aPos")
        .unwrap()
        .1 as usize;
    let loc_skin = link
        .attrib_locations
        .iter()
        .find(|(n, _)| n == "aSkinIdx")
        .unwrap()
        .1 as usize;
    let loc_inst = link
        .attrib_locations
        .iter()
        .find(|(n, _)| n == "aInstMat")
        .unwrap()
        .1 as usize;
    let u_color = link
        .uniform_locations
        .iter()
        .find(|(n, _)| n == "uColor")
        .unwrap()
        .1;
    let u_bone = link
        .uniform_locations
        .iter()
        .find(|(n, _)| n == "uBoneTex")
        .unwrap()
        .1;

    // Two unit quads via 2 instances:
    //   Instance 0: left half (x in [-0.9, -0.1]), near z = -0.5
    //   Instance 1: right half (x in [0.1, 0.9]), far z = 0.5
    let quad_verts: [f32; 18] = [
        -0.4, -0.4, 0.0, 0.4, -0.4, 0.0, -0.4, 0.4, 0.0, 0.4, -0.4, 0.0, 0.4, 0.4, 0.0, -0.4, 0.4,
        0.0,
    ];
    // Uint16 unnormalized skin index buffer (tests automatic Uint16x4 -> Float32x4 widening!)
    let skin_u16: [u16; 24] = [0; 24];
    // Column-major 4x4 translation matrices for 2 instances
    let inst_mats: [f32; 32] = [
        // Instance 0: translate(-0.5, 0, -0.5)
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, -0.5, 0.0, -0.5, 1.0,
        // Instance 1: translate(+0.5, 0, +0.5)
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.5, 0.0, 0.5, 1.0,
    ];
    // 2x1 RGBA32F bone data texture (texel 0 = white [1, 1, 1, 1])
    let bone_f32: [f32; 8] = [1.0, 1.0, 1.0, 1.0, 0.0, 0.0, 0.0, 1.0];

    let mut draw_state = WebGlDrawState {
        prog_id: 1,
        fbo_id: 0,
        viewport: [0, 0, w as i32, h as i32],
        depth_test: true,
        depth_mask: true,
        depth_func: 0x0201, // LESS
        ..WebGlDrawState::default()
    };
    draw_state.attribs[loc_pos] = WebGlAttribState {
        enabled: true,
        buf_id: 1,
        size: 3,
        gl_type: 0x1406,
        stride: 12,
        offset: 0,
        ..Default::default()
    };
    draw_state.attribs[loc_skin] = WebGlAttribState {
        enabled: true,
        buf_id: 2,
        size: 4,
        gl_type: 0x1403, // UNSIGNED_SHORT (unnormalized!)
        normalized: false,
        stride: 8,
        offset: 0,
        ..Default::default()
    };
    for col in 0..4 {
        draw_state.attribs[loc_inst + col] = WebGlAttribState {
            enabled: true,
            buf_id: 3,
            size: 4,
            gl_type: 0x1406,
            stride: 64,
            offset: (col * 16) as u32,
            divisor: 1,
            ..Default::default()
        };
    }
    draw_state.tex_units_2d[0] = 10;

    let cmds = vec![
        WebGlCmd::BufferData {
            buf_id: 1,
            target: 0x8892,
            data: bytemuck::cast_slice(&quad_verts).to_vec(),
        },
        WebGlCmd::BufferData {
            buf_id: 2,
            target: 0x8892,
            data: bytemuck::cast_slice(&skin_u16).to_vec(),
        },
        WebGlCmd::BufferData {
            buf_id: 3,
            target: 0x8892,
            data: bytemuck::cast_slice(&inst_mats).to_vec(),
        },
        WebGlCmd::TexImage2D {
            tex_id: 10,
            target: 0x0DE1,
            level: 0,
            internal_format: 0x8814, // RGBA32F
            width: 2,
            height: 1,
            format: 0x1908,
            gl_type: 0x1406,
            unpack: WebGlUnpackParams::default(),
            pixels: Some(bytemuck::cast_slice(&bone_f32).to_vec()),
        },
        WebGlCmd::SetUniform {
            prog_id: 1,
            uniform_id: u_bone,
            value: WebGlUniformValue::Ints {
                comps: 1,
                data: vec![0],
            },
        },
        WebGlCmd::SetUniform {
            prog_id: 1,
            uniform_id: u_color,
            value: WebGlUniformValue::Floats {
                comps: 3,
                data: vec![0.0, 1.0, 0.0],
            },
        },
        WebGlCmd::Clear {
            fbo_id: 0,
            mask: 0x4100, // COLOR | DEPTH
            color: [0.0, 0.0, 0.2, 1.0],
            depth: 1.0,
            stencil: 0,
            color_mask: [true; 4],
            depth_mask: true,
            scissor_enabled: false,
            scissor: [0, 0, w as i32, h as i32],
        },
        WebGlCmd::DrawArrays {
            state: Box::new(draw_state.clone()),
            mode: 4, // TRIANGLES
            first: 0,
            count: 6,
            instance_count: 2,
        },
    ];

    assert!(webgl_execute(ctx_id, w, h, false, &cmds));
    let (rw, rh, px) = webgl_readback(ctx_id).expect("readback");
    assert_eq!((rw, rh), (w, h));

    let sample = |x: u32, y: u32| -> [u8; 4] {
        let i = ((y * w + x) * 4) as usize;
        [px[i], px[i + 1], px[i + 2], px[i + 3]]
    };
    // Left instance center (x=16, y=32) & Right instance center (x=48, y=32) must be bright green!
    let left_px = sample(16, 32);
    let right_px = sample(48, 32);
    let corner_px = sample(2, 2);
    assert!(
        left_px[1] > 240 && left_px[0] < 10 && left_px[3] == 255,
        "left instance must be green, got {left_px:?}"
    );
    assert!(
        right_px[1] > 240 && right_px[0] < 10 && right_px[3] == 255,
        "right instance must be green, got {right_px:?}"
    );
    assert!(
        corner_px[2] > 40 && corner_px[1] < 10 && corner_px[3] == 255,
        "background corner must be dark blue, got {corner_px:?}"
    );

    // --- 2. Pipeline cache hit on second identical frame ---
    let before_p = webgl_cache_stats();
    assert!(webgl_execute(
        ctx_id,
        w,
        h,
        false,
        &[cmds.last().unwrap().clone()]
    ));
    let after_p = webgl_cache_stats();
    assert!(
        after_p.pipeline_hits > before_p.pipeline_hits
            && after_p.pipeline_misses == before_p.pipeline_misses,
        "second steady-state frame must hit RenderPipeline cache: before={before_p:?} after={after_p:?}"
    );

    // --- 3. Offscreen FBO shadow-map render-to-texture + sample in main pass ---
    let vs_tex = r#"#version 300 es
        in vec2 aPos;
        out vec2 vUv;
        void main() {
            vUv = aPos * 0.5 + 0.5;
            gl_Position = vec4(aPos, 0.0, 1.0);
        }
    "#;
    let fs_tex = r#"#version 300 es
        precision highp float;
        uniform sampler2D uShadow;
        in vec2 vUv;
        out vec4 outCol;
        void main() {
            outCol = texture(uShadow, vUv);
        }
    "#;
    let link_tex = webgl_link_program(ctx_id, 3, vs_tex, fs_tex, &BoundAttribsMap::default())
        .expect("GPU available");
    assert!(link_tex.ok, "tex link failed: {}", link_tex.info_log);
    let loc_tpos = link_tex
        .attrib_locations
        .iter()
        .find(|(n, _)| n == "aPos")
        .unwrap()
        .1 as usize;
    let u_sh = link_tex
        .uniform_locations
        .iter()
        .find(|(n, _)| n == "uShadow")
        .unwrap()
        .1;

    let fs_quad: [f32; 12] = [
        -1.0, -1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, 1.0, 1.0, -1.0, 1.0,
    ];
    let mut main_tex_state = WebGlDrawState {
        prog_id: 3,
        fbo_id: 0,
        viewport: [0, 0, w as i32, h as i32],
        ..WebGlDrawState::default()
    };
    main_tex_state.attribs[loc_tpos] = WebGlAttribState {
        enabled: true,
        buf_id: 4,
        size: 2,
        gl_type: 0x1406,
        stride: 8,
        offset: 0,
        ..Default::default()
    };
    main_tex_state.tex_units_2d[1] = 20;

    let fbo_cmds = vec![
        WebGlCmd::BufferData {
            buf_id: 4,
            target: 0x8892,
            data: bytemuck::cast_slice(&fs_quad).to_vec(),
        },
        // Create 32x32 shadow-map color texture + depth renderbuffer attached to FBO 5
        WebGlCmd::TexImage2D {
            tex_id: 20,
            target: 0x0DE1,
            level: 0,
            internal_format: 0x8058, // RGBA8
            width: 32,
            height: 32,
            format: 0x1908,
            gl_type: 0x1401,
            unpack: WebGlUnpackParams::default(),
            pixels: None,
        },
        WebGlCmd::RenderbufferStorage {
            rb_id: 7,
            internal_format: 0x81A5, // DEPTH_COMPONENT16
            width: 32,
            height: 32,
        },
        WebGlCmd::FramebufferTexture2D {
            fbo_id: 5,
            attachment: 0x8CE0,
            tex_id: 20,
            level: 0,
        },
        WebGlCmd::FramebufferRenderbuffer {
            fbo_id: 5,
            attachment: 0x8D00,
            rb_id: 7,
        },
        // Clear offscreen FBO 5 to bright orange [1.0, 0.5, 0.0, 1.0]
        WebGlCmd::Clear {
            fbo_id: 5,
            mask: 0x4100,
            color: [1.0, 0.5, 0.0, 1.0],
            depth: 1.0,
            stencil: 0,
            color_mask: [true; 4],
            depth_mask: true,
            scissor_enabled: false,
            scissor: [0, 0, 32, 32],
        },
        // Sample FBO 5 texture onto default FB 0
        WebGlCmd::SetUniform {
            prog_id: 3,
            uniform_id: u_sh,
            value: WebGlUniformValue::Ints {
                comps: 1,
                data: vec![1],
            },
        },
        WebGlCmd::DrawArrays {
            state: Box::new(main_tex_state),
            mode: 4,
            first: 0,
            count: 6,
            instance_count: 1,
        },
    ];
    assert!(webgl_execute(ctx_id, w, h, false, &fbo_cmds));
    let (_, _, px2) = webgl_readback(ctx_id).expect("readback after FBO sample");
    let mid = ((32 * w + 32) * 4) as usize;
    assert!(
        px2[mid] > 245 && (px2[mid + 1] as i32 - 128).abs() <= 3 && px2[mid + 2] < 5,
        "sampled FBO color must be orange (~[255,128,0,255]), got {:?}",
        &px2[mid..mid + 4]
    );

    webgl_destroy(ctx_id);
}

#[test]
fn gpu_webgl_fs_only_varying_modf_dfdy_and_zero_copy_compositing() {
    if !crate::gpu_enabled_nonblocking() {
        return;
    }
    let ctx_id = 1_000_077_778u64;
    let (w, h) = (64u32, 64u32);

    // Three.js `MeshBasicMaterial` + `flatShading` + `modf` combination:
    // - FS declares `varying vec3 vNormal` omitted by VS (synthesized automatically);
    // - FS uses `modf` and `dFdy` (verifying OpenGL bottom-up derivative sign).
    let vs = r#"#version 300 es
        in vec2 aPos;
        out vec3 vPos;
        void main() {
            vPos = vec3(aPos, 0.0);
            gl_Position = vec4(aPos, 0.0, 1.0);
        }
    "#;
    let fs = r#"#version 300 es
        precision highp float;
        in vec3 vPos;
        in vec3 vNormal;
        out vec4 fragColor;
        void main() {
            float whole;
            float frac = modf(1.25, whole);
            vec3 n = normalize(cross(dFdx(vPos), dFdy(vPos)));
            // OpenGL bottom-up `cross(dFdx, dFdy)` on XY plane points +Z (n.z > 0.9).
            fragColor = vec4(clamp(n.z, 0.0, 1.0), frac * 2.0 + vNormal.x, 0.0, 1.0);
        }
    "#;
    let link = webgl_link_program(ctx_id, 1, vs, fs, &BoundAttribsMap::default())
        .expect("GPU link must run");
    assert!(link.ok, "link failed: {}", link.info_log);
    let a_pos = link
        .attrib_locations
        .iter()
        .find(|(n, _)| n == "aPos")
        .unwrap()
        .1 as usize;

    let quad: [f32; 12] = [
        -1.0, -1.0, 1.0, -1.0, 1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, 1.0,
    ];
    let quad_bytes: Vec<u8> = quad.iter().flat_map(|v| v.to_le_bytes()).collect();
    let mut state = WebGlDrawState {
        prog_id: 1,
        fbo_id: 0,
        viewport: [0, 0, w as i32, h as i32],
        scissor: [0, 0, w as i32, h as i32],
        ..Default::default()
    };
    state.attribs[a_pos] = WebGlAttribState {
        enabled: true,
        buf_id: 1,
        size: 2,
        gl_type: 0x1406,
        ..Default::default()
    };
    assert!(webgl_execute(
        ctx_id,
        w,
        h,
        false,
        &[
            WebGlCmd::BufferData {
                buf_id: 1,
                target: 0x8892,
                data: quad_bytes,
            },
            WebGlCmd::Clear {
                fbo_id: 0,
                mask: 0x4000,
                color: [0.0, 0.0, 0.0, 1.0],
                depth: 1.0,
                stencil: 0,
                color_mask: [true; 4],
                depth_mask: true,
                scissor_enabled: false,
                scissor: [0, 0, w as i32, h as i32],
            },
            WebGlCmd::DrawArrays {
                state: Box::new(state),
                mode: 4,
                first: 0,
                count: 6,
                instance_count: 1,
            },
        ],
    ));

    // Zero-copy composite the VRAM WebGL texture + a translucent blue GPU Canvas2D
    // HUD texture on top (identical to `<canvas id="gl">` + `<canvas id="hud">`).
    let hud_id = 77_779u64;
    assert!(crate::canvas2d_execute(
        hud_id,
        w,
        h,
        &[
            crate::Canvas2dCmd::ClearAll,
            crate::Canvas2dCmd::FillRect {
                x: 0.0,
                y: 0.0,
                w: 32.0,
                h: 64.0,
                color: [0, 0, 255, 255],
                xf: None,
            },
        ],
    ));
    let full = diting_layout::Rect {
        x: 0.0,
        y: 0.0,
        width: w as f32,
        height: h as f32,
    };
    let items = vec![
        diting_layout::PaintItem::Image {
            rect: full,
            paint_rect: full,
            image: diting_layout::DecodedImage::new_gpu_canvas(w, h, ctx_id),
            alpha: 1.0,
        },
        diting_layout::PaintItem::Image {
            rect: full,
            paint_rect: full,
            image: diting_layout::DecodedImage::new_gpu_canvas(w, h, hud_id),
            alpha: 0.5,
        },
    ];
    let fonts = diting_layout::diting_fonts::font_book();
    let mut canvas =
        diting_layout::paint::Canvas::new_filled(w as usize, h as usize, [0, 0, 0, 255]);
    assert!(
        crate::execute_band_gpu_force(&items, &fonts, &mut canvas, 0.0, 0.0),
        "GPU zero-copy composite succeeds"
    );
    let comp = &canvas.data;

    // Right half (x=48, y=32): pure WebGL pixel -> R ~ 255 (dFdy +Z!), G ~ 128 (modf 0.25*2), B ~ 0.
    let right = ((32 * w + 48) * 4) as usize;
    assert!(
        comp[right] > 240 && (comp[right + 1] as i32 - 128).abs() <= 4 && comp[right + 2] < 5,
        "WebGL pixel must have +Z dFdy normal and modf=0.25*2, got {:?}",
        &comp[right..right + 4]
    );
    // Left half (x=16, y=32): 50% blue HUD alpha-blended over WebGL R=255, G=128 -> B ~ 128, R ~ 127.
    let left = ((32 * w + 16) * 4) as usize;
    assert!(
        comp[left] > 100 && comp[left] < 155 && comp[left + 2] > 100 && comp[left + 2] < 155,
        "2D overlay must alpha-composite cleanly over WebGL texture, got {:?}",
        &comp[left..left + 4]
    );

    crate::canvas2d_destroy(hud_id);
    webgl_destroy(ctx_id);
}

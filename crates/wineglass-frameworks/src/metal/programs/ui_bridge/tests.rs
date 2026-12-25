use super::*;
use crate::metal::{message, render};
fn call(g: &mut FrameworkState, m: &mut GuestMemory, id: u64, sel: &str, args: &[u64]) -> u64 {
    let mut a = [0; 8];
    a[0] = id;
    a[2..2 + args.len()].copy_from_slice(args);
    match render::send(g, sel, a, [0; 8], m).or_else(|| message(g, sel, a, m)) {
        Some(StubOutcome::Return(v)) => v,
        _ => panic!("unsupported {sel}"),
    }
}
#[test]
fn exact_clear_library_reflects_two_functions_and_draws_actual_sparse_vertex_colors() {
    let source = super::super::CLEAR_SOURCE;
    assert!(matches!(
        super::super::compile(source),
        Some((_, Stage::ClearLibrary))
    ));
    assert!(
        super::super::compile(&source.replace("return input.color;", "return half4(1);")).is_none()
    );
    let mut g = FrameworkState::new();
    let mut m = GuestMemory::new();
    let dev = g.objc.alloc_object("MTLDevice");
    g.metal.device = Some(dev);
    macro_rules! msg{($id:expr,$sel:expr $(,$arg:expr)* $(,)?)=>{call(&mut g,&mut m,$id,$sel,&[$($arg),*])}}
    let text = g.ns_string(format!("{source}\0"));
    let lib = msg!(dev, "newLibraryWithSource:options:error:", text, 0, 0);
    assert_ne!(lib, 0);
    let vertex = g.ns_string("clear_vprog".into());
    let fragment = g.ns_string("clear_fshader".into());
    let unknown = g.ns_string("other".into());
    let v = msg!(lib, "newFunctionWithName:", vertex);
    let f = msg!(lib, "newFunctionWithName:", fragment);
    assert_ne!(v, 0);
    assert_ne!(f, 0);
    assert_ne!(v, f);
    assert_eq!(msg!(lib, "newFunctionWithName:", unknown), 0);
    assert_eq!(msg!(v, "functionType"), 1);
    assert_eq!(msg!(f, "functionType"), 2);
    let reflect = msg!(v, "vertexAttributes");
    let reflected = g.arrays[&reflect].clone();
    assert_eq!(reflected.len(), 2);
    assert_eq!(msg!(reflected[0], "attributeIndex"), 0);
    assert_eq!(msg!(reflected[1], "attributeIndex"), 3);

    let vd = g.objc.alloc_object("MTLVertexDescriptor");
    let attributes = msg!(vd, "attributes");
    let layouts = msg!(vd, "layouts");
    let pos_attr = msg!(attributes, "objectAtIndexedSubscript:", 0);
    let color_attr = msg!(attributes, "objectAtIndexedSubscript:", 3);
    msg!(pos_attr, "setFormat:", 31); // float4
    msg!(pos_attr, "setBufferIndex:", 8);
    msg!(color_attr, "setFormat:", 9); // normalized uchar4 converted to half4
    msg!(color_attr, "setBufferIndex:", 9);
    let pl = msg!(layouts, "objectAtIndexedSubscript:", 8);
    let cl = msg!(layouts, "objectAtIndexedSubscript:", 9);
    msg!(pl, "setStride:", 16);
    msg!(cl, "setStride:", 4);
    let desc = g.objc.alloc_object("MTLRenderPipelineDescriptor");
    msg!(desc, "setVertexFunction:", v);
    msg!(desc, "setFragmentFunction:", f);
    msg!(desc, "setVertexDescriptor:", vd);
    let colors = msg!(desc, "colorAttachments");
    let ac = msg!(colors, "objectAtIndexedSubscript:", 0);
    msg!(ac, "setPixelFormat:", 70);
    msg!(ac, "setWriteMask:", 8); // red only
    let pso = msg!(dev, "newRenderPipelineStateWithDescriptor:error:", desc, 0);
    assert_ne!(pso, 0);
    assert_eq!(g.metal.programs.ui.psos[&pso].attrs[0].slot, 8);
    assert_eq!(g.metal.programs.ui.psos[&pso].attrs[1].slot, 9);
    let dst = g.objc.alloc_object("MTLTexture");
    g.metal.textures.drawable(dst, 4, 4, 70);
    assert!(g.metal.textures.clear(dst, [10, 20, 30, 40]));
    let pass = g.objc.alloc_object("MTLRenderPassDescriptor");
    let colors = msg!(pass, "colorAttachments");
    let a = msg!(colors, "objectAtIndexedSubscript:", 0);
    msg!(a, "setTexture:", dst);
    msg!(a, "setLoadAction:", 1);
    msg!(a, "setStoreAction:", 1);
    let queue = msg!(dev, "newCommandQueue");
    let cmd = msg!(queue, "commandBuffer");
    let enc = msg!(cmd, "renderCommandEncoderWithDescriptor:", pass);
    msg!(enc, "setRenderPipelineState:", pso);
    let position = m.allocate_scratch(64).unwrap();
    let mut pos_bytes = Vec::new();
    for (x, y) in [(-1f32, -1f32), (1., -1.), (-1., 1.), (1., 1.)] {
        for c in [x, y, 0.5, 1.] {
            pos_bytes.extend_from_slice(&c.to_le_bytes());
        }
    }
    m.write_bytes(position, &pos_bytes).unwrap();
    let color = m.allocate_scratch(16).unwrap();
    m.write_bytes(
        color,
        &[64, 0, 0, 255, 192, 0, 0, 255, 64, 0, 0, 255, 192, 0, 0, 255],
    )
    .unwrap();
    msg!(enc, "setVertexBytes:length:atIndex:", position, 64, 8);
    msg!(enc, "setVertexBytes:length:atIndex:", color, 16, 9);
    msg!(enc, "drawPrimitives:vertexStart:vertexCount:", 4, 0, 4);
    msg!(enc, "endEncoding");
    msg!(cmd, "commit");
    let (_, rgba) = g.metal.textures.rgba(dst).unwrap();
    // Interpolate actual per-vertex color; preserve masked G, B and A.
    for row in rgba.chunks_exact(16) {
        assert!(row[0] > 64 && row[0] < row[4]);
        assert!(row[4] < row[8] && row[8] < row[12] && row[12] < 192);
        for p in row.chunks_exact(4) {
            assert_eq!(&p[1..], &[20, 30, 40]);
        }
    }
}

#[test]
fn canvas_bridge_obeys_descriptor_offsets_inline_snapshots_and_late_index_writes() {
    sampled_indexed_fixture(false, false, false, false, false, None);
}
#[test]
fn splash_bridge_uses_swapped_attributes_and_actual_vertex_uniform_layout() {
    sampled_indexed_fixture(true, false, false, false, false, None);
}
#[test]
fn graph_mesh_uses_two_attributes_and_no_fragment_resources() {
    sampled_indexed_fixture(false, true, false, false, false, None);
}
#[test]
fn graph_depth_only_pipeline_writes_depth16_without_color() {
    sampled_indexed_fixture(false, true, true, false, false, None);
}
#[test]
fn diffuse_graph_uses_two_attributes_and_real_material_and_texture() {
    sampled_indexed_fixture(false, false, false, true, false, None);
}
#[test]
fn directional_shadow_depth_pipeline_uses_real_bias_and_depth_plane() {
    sampled_indexed_fixture(false, true, true, false, true, None);
}
#[test]
fn same_mobile_particle_shader_obeys_additive_and_alpha_blended_psos() {
    for additive in [true, false] {
        sampled_indexed_fixture(
            false,
            false,
            false,
            false,
            false,
            Some((particles::Variant::Mobile, additive)),
        );
    }
}
#[test]
fn legacy_additive_particle_uses_tint_and_alpha_saturation() {
    sampled_indexed_fixture(
        false,
        false,
        false,
        false,
        false,
        Some((particles::Variant::Legacy, true)),
    );
}
fn sampled_indexed_fixture(
    splash: bool,
    mesh_draw: bool,
    depth_only: bool,
    diffuse: bool,
    shadow_draw: bool,
    particle: Option<(particles::Variant, bool)>,
) {
    let mut g = FrameworkState::new();
    let mut m = GuestMemory::new();
    let dev = g.objc.alloc_object("MTLDevice");
    g.metal.device = Some(dev);
    let obj = |g: &mut FrameworkState, n: &str| g.objc.alloc_object(n);
    let src = obj(&mut g, "MTLTexture");
    let dst = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(src, 1, 1, 70);
    g.metal.textures.drawable(dst, 4, 4, 70);
    assert!(g.metal.textures.clear(src, [41, 113, 179, 255]));
    assert!(g.metal.textures.clear(
        dst,
        if particle.is_some() {
            [20, 30, 40, 50]
        } else {
            [0; 4]
        }
    ));
    // Shader compiler has separate reflection, specialization and source-matching tests.
    let v = obj(&mut g, "MTLFunction");
    let f = obj(&mut g, "MTLFunction");
    g.metal.programs.functions.insert(
        v,
        (
            "vert".into(),
            if let Some((v, _)) = particle {
                Stage::ParticleVertex(v)
            } else if shadow_draw {
                Stage::ShadowVertex(shadow::Layout::Graph)
            } else if diffuse {
                Stage::Diffuse2dVertex
            } else if mesh_draw {
                Stage::MeshVertex(mesh::Layout::Graph)
            } else if splash {
                Stage::SplashVertex
            } else {
                Stage::UiVertex
            },
        ),
    );
    g.metal.programs.functions.insert(
        f,
        (
            "frag".into(),
            if let Some((v, _)) = particle {
                Stage::ParticleFragment(v)
            } else if shadow_draw {
                Stage::ShadowFragment
            } else if diffuse {
                Stage::Diffuse2dFragment
            } else if mesh_draw {
                Stage::MeshFragment(mesh::Color::Opaque)
            } else if splash {
                Stage::SplashFragment
            } else {
                Stage::UiFragment(sh::Fragment {
                    mask: false,
                    cutout: false,
                    premultiply: false,
                })
            },
        ),
    );
    macro_rules! msg{($id:expr,$sel:expr $(,$arg:expr)* $(,)?)=>{call(&mut g,&mut m,$id,$sel,&[$($arg),*])}}
    let vd = obj(&mut g, "MTLVertexDescriptor");
    let attribs = msg!(vd, "attributes");
    let layouts = msg!(vd, "layouts");
    let stream = msg!(layouts, "objectAtIndexedSubscript:", 8);
    msg!(stream, "setStride:", 24);
    let attrs = if shadow_draw {
        [(30, 0), (30, 12), (29, 0)]
    } else if splash || diffuse {
        [(30, 0), (29, 16), (9, 12)]
    } else {
        [(30, 0), (9, 12), (29, 16)]
    };
    for (i, (fmt, off)) in attrs
        .into_iter()
        .take(if mesh_draw || diffuse { 2 } else { 3 })
        .enumerate()
    {
        let a = msg!(attribs, "objectAtIndexedSubscript:", i as u64);
        msg!(a, "setFormat:", fmt);
        msg!(a, "setBufferIndex:", 8);
        msg!(a, "setOffset:", off);
    }
    let desc = obj(&mut g, "MTLRenderPipelineDescriptor");
    msg!(desc, "setVertexFunction:", v);
    msg!(desc, "setFragmentFunction:", f);
    msg!(desc, "setVertexDescriptor:", vd);
    msg!(stream, "setStride:", 1); // descriptor setter copies
    if depth_only {
        msg!(desc, "setDepthAttachmentPixelFormat:", 250);
    } else {
        let arr = msg!(desc, "colorAttachments");
        let ac = msg!(arr, "objectAtIndexedSubscript:", 0);
        msg!(ac, "setPixelFormat:", 70);
        if let Some((_, additive)) = particle {
            msg!(ac, "setBlendingEnabled:", 1);
            msg!(ac, "setSourceRGBBlendFactor:", 4);
            msg!(
                ac,
                "setDestinationRGBBlendFactor:",
                if additive { 1 } else { 5 }
            );
            msg!(ac, "setSourceAlphaBlendFactor:", 4);
            msg!(
                ac,
                "setDestinationAlphaBlendFactor:",
                if additive { 1 } else { 5 }
            );
        }
    }
    let pso = msg!(dev, "newRenderPipelineStateWithDescriptor:error:", desc, 0);
    assert_ne!(pso, 0);
    if diffuse {
        assert_eq!(g.metal.programs.ui.psos[&pso].attrs.len(), 2);
        // Texture-sampling graph cannot pair with an unrelated splash fragment.
        let wrong = obj(&mut g, "MTLFunction");
        g.metal
            .programs
            .functions
            .insert(wrong, ("other".into(), Stage::SplashFragment));
        msg!(desc, "setFragmentFunction:", wrong);
        assert_eq!(
            msg!(dev, "newRenderPipelineStateWithDescriptor:error:", desc, 0),
            0
        );
    }
    let pass = obj(&mut g, "MTLRenderPassDescriptor");
    let depth = obj(&mut g, "MTLTexture");
    if depth_only {
        g.metal.textures.drawable(depth, 4, 4, 250);
        let da = msg!(pass, "depthAttachment");
        msg!(da, "setTexture:", depth);
        msg!(da, "setLoadAction:", 2);
        msg!(da, "setStoreAction:", 1);
    } else {
        let colors = msg!(pass, "colorAttachments");
        let ac = msg!(colors, "objectAtIndexedSubscript:", 0);
        msg!(ac, "setTexture:", dst);
        msg!(ac, "setStoreAction:", 1);
    }
    let q = msg!(dev, "newCommandQueue");
    let cmd = msg!(q, "commandBuffer");
    let e = msg!(cmd, "renderCommandEncoderWithDescriptor:", pass);
    msg!(e, "setRenderPipelineState:", pso);
    if depth_only {
        let d = obj(&mut g, "MTLDepthStencilDescriptor");
        msg!(d, "setDepthWriteEnabled:", 1);
        let ds = msg!(dev, "newDepthStencilStateWithDescriptor:", d);
        msg!(e, "setDepthStencilState:", ds);
    }
    if !mesh_draw {
        msg!(e, "setFragmentTexture:atIndex:", src, 0);
        let sd = obj(&mut g, "MTLSamplerDescriptor");
        let ss = msg!(dev, "newSamplerStateWithDescriptor:", sd);
        msg!(e, "setFragmentSamplerState:atIndex:", ss, 0);
    }
    let base = m.allocate_scratch(752).unwrap();
    let zero = [0; 752];
    let one = 1f32.to_bits();
    let slots: &[(u64, u64)] = if particle.is_some() {
        &[(0, 16), (1, 64), (2, 336)]
    } else if shadow_draw {
        &[(0, 92), (1, 108)]
    } else if mesh_draw || diffuse {
        &[(0, 64), (1, 64)]
    } else if splash {
        &[(0, 64), (1, 752), (2, 16)]
    } else {
        &[(0, 56), (1, 112), (2, 64), (3, 336)]
    };
    for &(slot, len) in slots {
        m.write_bytes(base, &zero).unwrap();
        let ones: &[u64] = if particle.is_some() {
            match slot {
                0 => &[0, 4],
                1 => &[0, 20, 40, 60],
                _ => &[272, 292, 312, 332],
            }
        } else if shadow_draw {
            if slot == 0 {
                &[0, 20, 40, 60, 88]
            } else {
                &[0, 20, 40, 60, 64, 84, 104]
            }
        } else if mesh_draw || diffuse {
            &[0, 20, 40, 60]
        } else {
            match (splash, slot) {
                (true, 0) => &[0, 20, 40, 60],
                (true, 1) => &[0, 20, 40, 60, 720, 724, 728, 732, 736, 740],
                (true, 2) => &[0, 4, 8, 12],
                (false, 0) => &[0, 4, 8, 12, 32, 36],
                (false, 1) => &[96, 100],
                (false, 2) => &[0, 20, 40, 60],
                _ => &[80, 100, 272, 292, 312, 332],
            }
        };
        for &off in ones {
            m.write_u32(base + off, one).unwrap()
        }
        if shadow_draw && slot == 0 {
            m.write_u32(base + 64, 0.125f32.to_bits()).unwrap();
        }
        msg!(e, "setVertexBytes:length:atIndex:", base, len, slot);
    }
    m.write_bytes(base, &zero).unwrap();
    if splash || diffuse {
        m.write_u32(base, 1.25f32.to_bits()).unwrap();
    }
    if !mesh_draw && particle.is_none() {
        msg!(
            e,
            "setFragmentBytes:length:atIndex:",
            base,
            if splash || diffuse { 8 } else { 16 },
            0
        );
    }
    if matches!(particle, Some((particles::Variant::Legacy, _))) {
        for (i, c) in [1f32, 1., 0.25, 1.].into_iter().enumerate() {
            m.write_u32(base + 4 * i as u64, c.to_bits()).unwrap();
        }
        msg!(e, "setFragmentBytes:length:atIndex:", base, 16, 0);
    }
    if diffuse {
        // Material color begins at offset 16, not the texture size field.
        for (i, c) in [0.8f32, 0.2, 0., 0.5].into_iter().enumerate() {
            m.write_u32(base + 16 + 4 * i as u64, c.to_bits()).unwrap();
        }
        msg!(e, "setFragmentBytes:length:atIndex:", base, 32, 1);
    }
    let vb = msg!(dev, "newBufferWithLength:options:", 104, 0);
    let vp = msg!(vb, "contents");
    for (i, (x, y)) in [(-1f32, -1f32), (1., -1.), (-1., 1.), (1., 1.)]
        .into_iter()
        .enumerate()
    {
        let addr = vp + 8 + i as u64 * 24;
        m.write_u32(addr, x.to_bits()).unwrap();
        m.write_u32(addr + 8, 0.5f32.to_bits()).unwrap();
        m.write_u32(addr + 4, y.to_bits()).unwrap();
        if shadow_draw {
            m.write_u32(addr + 20, 1f32.to_bits()).unwrap();
        }
        m.write_u32(
            addr + 12,
            if shadow_draw {
                0
            } else if particle.is_some() {
                u32::from_le_bytes([128, 64, 255, 128])
            } else if mesh_draw {
                u32::from_le_bytes([41, 113, 179, 128])
            } else {
                u32::MAX
            },
        )
        .unwrap();
    }
    msg!(e, "setVertexBuffer:offset:atIndex:", vb, 8, 8);
    let ib = msg!(dev, "newBufferWithLength:options:", 16, 0);
    let ip = msg!(ib, "contents");
    msg!(
        e,
        "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:",
        3,
        6,
        0,
        ib,
        4
    );
    msg!(e, "endEncoding");
    // Command-buffer index/version state remains live until commit; inline data does not.
    m.write_bytes(ip + 4, &[0, 0, 1, 0, 2, 0, 2, 0, 1, 0, 3, 0])
        .unwrap();
    msg!(cmd, "commit");
    assert_eq!(msg!(cmd, "status"), 4);
    let (_, pixels) = g.metal.textures.rgba(dst).unwrap();
    assert_eq!(pixels.len(), 64);
    if depth_only {
        assert_eq!(pixels, [0; 64]);
        m.write_bytes(base, &[0; 96]).unwrap();
        for (off, n) in [(24, 4), (32, 4), (40, 1)] {
            m.write_u64(base + off, n).unwrap();
        }
        msg!(
            depth,
            "getBytes:bytesPerRow:fromRegion:mipmapLevel:",
            base + 64,
            8,
            base,
            0
        );
        let expected = if shadow_draw { [255, 159] } else { [0, 128] };
        assert_eq!(m.read_bytes(base + 64, 32).unwrap(), expected.repeat(16));
        return;
    }
    let expected = if let Some((v, add)) = particle {
        match (v, add) {
            (particles::Variant::Mobile, true) => [30, 44, 130, 114],
            (particles::Variant::Mobile, false) => [20, 29, 110, 89],
            (particles::Variant::Legacy, _) => [61, 87, 130, 255],
        }
    } else if diffuse {
        [123u8, 82, 90, 255]
    } else {
        [41u8, 113, 179, 255]
    };
    for pixel in pixels.chunks_exact(4) {
        for (c, w) in pixel.iter().zip(expected) {
            assert!(c.abs_diff(w) <= 1, "{pixel:?}")
        }
    }
}
#[test]
fn canvas_bridge_rejects_missing_streams_and_truncated_attributes() {
    let m = GuestMemory::new();
    let mut streams = HashMap::new();
    let buffers = HashMap::new();
    let attr = Attribute {
        slot: 7,
        offset: 2,
        format: 9,
        step: 1,
        rate: 1,
        stride: 8,
    };
    assert!(fetch(attr, 0, 0, &streams, &buffers, &m).is_none());
    streams.insert(7, Input::Bytes(Arc::from([0u8, 0, 255, 128, 64, 255])));
    assert_eq!(
        fetch(attr, 0, 0, &streams, &buffers, &m).unwrap(),
        [1., 128. / 255., 64. / 255., 1.]
    );
    assert!(fetch(attr, 1, 0, &streams, &buffers, &m).is_none());
}
#[test]
fn procedural_lerp_requires_flip_uniform_and_draws_without_vertex_streams() {
    let mut store = Store::default();
    store.drawable(1, 2, 2, 70);
    store.drawable(2, 2, 2, 70);
    assert!(store.clear(1, [252, 0, 0, 0]));
    assert!(store.clear(2, [0; 4]));
    let mut enc = Encoder {
        src: 1,
        pass: Some(UiPass {
            color: 2,
            depth: 0,
            stencil: 0,
            clear_depth: None,
            clear_stencil: None,
        }),
        ..Default::default()
    };
    let floats = |values: &[f32]| {
        Input::Bytes(
            values
                .iter()
                .flat_map(|x| x.to_le_bytes())
                .collect::<Vec<_>>()
                .into(),
        )
    };
    enc.f.insert(0, floats(&[2., 2.]));
    enc.f.insert(1, floats(&[0., 0., 1., 0., 0.25]));
    let mut draw = Draw {
        enc,
        pipeline: Pipeline {
            attrs: vec![],
            shader: geo::FragmentOp::ColorLerp,
            merged_canvas: false,
            color: ColorState {
                format: 70,
                ..Default::default()
            },
            blend: Default::default(),
            depth: 0,
            stencil: 0,
        },
        sampler: Default::default(),
        sampler2: None,
        sampler3: None,
        world_cookie_sampler: None,
        world_base_sampler: None,
        primitive: Primitive {
            mode: 3,
            start: 0,
            count: 3,
            indices: None,
            base: 0,
            instances: 1,
            base_instance: 0,
        },
    };
    let mem = GuestMemory::new();
    let buffers = HashMap::new();
    draw.enc.v.insert(0, floats(&[0.; 40]));
    let trace = Trace::new(true);
    assert!(draw
        .execute_checked(&mut store, &buffers, &mem, &trace)
        .is_none());
    let fault = trace.fault().unwrap();
    assert_eq!(fault.phase, "vertex-uniform");
    assert_eq!(
        fault.detail,
        Detail::Read {
            slot: Some(0),
            offset: 160,
            bytes: 4,
            available: Some(160)
        }
    );
    assert!(Trace::new(false).fault().is_none());
    assert!(!draw.execute(0, &mut store, &buffers, &mem));
    draw.enc.v.insert(0, floats(&[0.; 41]));
    assert!(draw.execute(0, &mut store, &buffers, &mem));
    assert_eq!(&store.rgba(2).unwrap().1[..], &[189, 0, 64, 255].repeat(4));
}

#[test]
fn simple_lit_graph_renders_real_main_and_third_sh_lane_material() {
    let mut g = FrameworkState::new();
    let mut m = GuestMemory::new();
    let dev = g.objc.alloc_object("MTLDevice");
    g.metal.device = Some(dev);
    let obj = |g: &mut FrameworkState, n: &str| g.objc.alloc_object(n);
    let src = obj(&mut g, "MTLTexture");
    let dst = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(src, 1, 1, 70);
    g.metal.textures.drawable(dst, 4, 4, 70);
    assert!(g.metal.textures.clear(src, [64, 128, 192, 128]));
    assert!(g.metal.textures.clear(dst, [0; 4]));
    let v = obj(&mut g, "MTLFunction");
    let f = obj(&mut g, "MTLFunction");
    g.metal
        .programs
        .functions
        .insert(v, ("vert".into(), Stage::SimpleLitVertex));
    g.metal
        .programs
        .functions
        .insert(f, ("frag".into(), Stage::SimpleLitFragment));
    macro_rules! msg{($id:expr,$sel:expr $(,$arg:expr)* $(,)?)=>{call(&mut g,&mut m,$id,$sel,&[$($arg),*])}}
    let vd = obj(&mut g, "MTLVertexDescriptor");
    let attribs = msg!(vd, "attributes");
    let layouts = msg!(vd, "layouts");
    let stream = msg!(layouts, "objectAtIndexedSubscript:", 8);
    msg!(stream, "setStride:", 36);
    for (i, (fmt, off)) in [(31, 0), (30, 16), (29, 28)].into_iter().enumerate() {
        let a = msg!(attribs, "objectAtIndexedSubscript:", i as u64);
        msg!(a, "setFormat:", fmt);
        msg!(a, "setBufferIndex:", 8);
        msg!(a, "setOffset:", off);
    }
    let desc = obj(&mut g, "MTLRenderPipelineDescriptor");
    msg!(desc, "setVertexFunction:", v);
    msg!(desc, "setFragmentFunction:", f);
    msg!(desc, "setVertexDescriptor:", vd);
    let arr = msg!(desc, "colorAttachments");
    let ac = msg!(arr, "objectAtIndexedSubscript:", 0);
    msg!(ac, "setPixelFormat:", 70);
    let pso = msg!(dev, "newRenderPipelineStateWithDescriptor:error:", desc, 0);
    assert_ne!(pso, 0);
    assert_eq!(g.metal.programs.ui.psos[&pso].attrs.len(), 3);
    let pass = obj(&mut g, "MTLRenderPassDescriptor");
    let colors = msg!(pass, "colorAttachments");
    let ac = msg!(colors, "objectAtIndexedSubscript:", 0);
    msg!(ac, "setTexture:", dst);
    msg!(ac, "setStoreAction:", 1);
    let q = msg!(dev, "newCommandQueue");
    let cmd = msg!(q, "commandBuffer");
    let enc = msg!(cmd, "renderCommandEncoderWithDescriptor:", pass);
    msg!(enc, "setRenderPipelineState:", pso);
    msg!(enc, "setFragmentTexture:atIndex:", src, 0);
    let sd = obj(&mut g, "MTLSamplerDescriptor");
    let ss = msg!(dev, "newSamplerStateWithDescriptor:", sd);
    msg!(enc, "setFragmentSamplerState:atIndex:", ss, 0);
    let base = m.allocate_scratch(544).unwrap();
    let put = |m: &mut GuestMemory, off: u64, vals: &[f32]| {
        for (i, v) in vals.iter().enumerate() {
            m.write_u32(base + off + 4 * i as u64, v.to_bits()).unwrap();
        }
    };
    let id = [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
    ];
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 0, &id);
    msg!(enc, "setVertexBytes:length:atIndex:", base, 64, 0);
    put(&mut m, 64, &id);
    // Blue irradiance is 1, encoded exclusively in the third SH lane.
    put(&mut m, 464, &[0., 0., 0., 1.]);
    msg!(enc, "setVertexBytes:length:atIndex:", base, 544, 1);
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 0, &[1., 1., 0., 0.]);
    msg!(enc, "setVertexBytes:length:atIndex:", base, 16, 2);
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 16, &[0., 0., 1.]);
    put(&mut m, 32, &[1., 1., 0.]);
    msg!(enc, "setFragmentBytes:length:atIndex:", base, 64, 0);
    // No additional lights used here, so no additional-light array may be invented.
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 184, &[1.]);
    msg!(enc, "setFragmentBytes:length:atIndex:", base, 224, 2);
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 32, &[1., 0.5, 0.25, 1.]);
    put(&mut m, 84, &[1.]);
    msg!(enc, "setFragmentBytes:length:atIndex:", base, 88, 3);
    let vb = msg!(dev, "newBufferWithLength:options:", 144, 0);
    let vp = msg!(vb, "contents");
    for (i, (x, y)) in [(-1f32, -1f32), (1., -1.), (-1., 1.), (1., 1.)]
        .into_iter()
        .enumerate()
    {
        let data = [x, y, 0.5, 1., 0., 0., 1., 0., 0.];
        for (j, v) in data.into_iter().enumerate() {
            m.write_u32(vp + 36 * i as u64 + 4 * j as u64, v.to_bits())
                .unwrap();
        }
    }
    msg!(enc, "setVertexBuffer:offset:atIndex:", vb, 0, 8);
    let ib = msg!(dev, "newBufferWithLength:options:", 12, 0);
    let ip = msg!(ib, "contents");
    m.write_bytes(ip, &[0, 0, 1, 0, 2, 0, 2, 0, 1, 0, 3, 0])
        .unwrap();
    msg!(
        enc,
        "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:",
        3,
        6,
        0,
        ib,
        0
    );
    msg!(enc, "endEncoding");
    // Uniform snapshots must survive stack reuse, and real texture contents
    // are looked up at command-buffer execution, as in the other shader paths.
    m.write_bytes(base, &[0; 544]).unwrap();
    msg!(cmd, "commit");
    assert_eq!(msg!(cmd, "status"), 4);
    let (_, pixels) = g.metal.textures.rgba(dst).unwrap();
    for px in pixels.chunks_exact(4) {
        for (&value, want) in px.iter().zip([64u8, 64, 48, 128]) {
            assert!(value.abs_diff(want) <= 1, "wrong shaded output {px:?}");
        }
    }
}

#[test]
fn bitmap_pipeline_uses_two_bound_textures_and_real_four_attributes() {
    let mut g = FrameworkState::new();
    let mut m = GuestMemory::new();
    let dev = g.objc.alloc_object("MTLDevice");
    g.metal.device = Some(dev);
    let obj = |g: &mut FrameworkState, n: &str| g.objc.alloc_object(n);
    let src = obj(&mut g, "MTLTexture");
    let src2 = obj(&mut g, "MTLTexture");
    let dst = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(src, 1, 1, 70);
    g.metal.textures.drawable(src2, 1, 1, 70);
    assert!(g.metal.textures.clear(src2, [64, 128, 192, 64]));
    g.metal.textures.drawable(dst, 4, 4, 70);
    assert!(g.metal.textures.clear(src, [64, 128, 192, 128]));
    assert!(g.metal.textures.clear(dst, [0; 4]));
    let v = obj(&mut g, "MTLFunction");
    let f = obj(&mut g, "MTLFunction");
    g.metal.programs.functions.insert(
        v,
        ("vert".into(), Stage::BitmapVertex(bitmap::Variant::Regular)),
    );
    g.metal.programs.functions.insert(
        f,
        (
            "frag".into(),
            Stage::BitmapFragment(bitmap::Variant::Regular, true),
        ),
    );
    macro_rules! msg{($id:expr,$sel:expr $(,$arg:expr)* $(,)?)=>{call(&mut g,&mut m,$id,$sel,&[$($arg),*])}}
    let vd = obj(&mut g, "MTLVertexDescriptor");
    let attribs = msg!(vd, "attributes");
    let layouts = msg!(vd, "layouts");
    let stream = msg!(layouts, "objectAtIndexedSubscript:", 8);
    msg!(stream, "setStride:", 76);
    for (i, (fmt, off)) in [(30, 0), (9, 40), (31, 44), (31, 60)]
        .into_iter()
        .enumerate()
    {
        let a = msg!(attribs, "objectAtIndexedSubscript:", i as u64);
        msg!(a, "setFormat:", fmt);
        msg!(a, "setBufferIndex:", 8);
        msg!(a, "setOffset:", off);
    }
    let desc = obj(&mut g, "MTLRenderPipelineDescriptor");
    msg!(desc, "setVertexFunction:", v);
    msg!(desc, "setFragmentFunction:", f);
    msg!(desc, "setVertexDescriptor:", vd);
    let arr = msg!(desc, "colorAttachments");
    let ac = msg!(arr, "objectAtIndexedSubscript:", 0);
    msg!(ac, "setPixelFormat:", 70);
    let pso = msg!(dev, "newRenderPipelineStateWithDescriptor:error:", desc, 0);
    assert_ne!(pso, 0);
    assert_eq!(g.metal.programs.ui.psos[&pso].attrs.len(), 4);
    let pass = obj(&mut g, "MTLRenderPassDescriptor");
    let colors = msg!(pass, "colorAttachments");
    let ac = msg!(colors, "objectAtIndexedSubscript:", 0);
    msg!(ac, "setTexture:", dst);
    msg!(ac, "setStoreAction:", 1);
    let q = msg!(dev, "newCommandQueue");
    let cmd = msg!(q, "commandBuffer");
    let enc = msg!(cmd, "renderCommandEncoderWithDescriptor:", pass);
    msg!(enc, "setRenderPipelineState:", pso);
    let ids = m.allocate_scratch(16).unwrap();
    m.write_u64(ids, src).unwrap();
    m.write_u64(ids + 8, src2).unwrap();
    msg!(enc, "setFragmentTextures:withRange:", ids, 0, 2);
    let sd = obj(&mut g, "MTLSamplerDescriptor");
    let ss = msg!(dev, "newSamplerStateWithDescriptor:", sd);
    msg!(sd, "setMinFilter:", 1);
    msg!(sd, "setMagFilter:", 1);
    let ss2 = msg!(dev, "newSamplerStateWithDescriptor:", sd);
    m.write_u64(ids, ss).unwrap();
    m.write_u64(ids + 8, ss2).unwrap();
    msg!(enc, "setFragmentSamplerStates:withRange:", ids, 0, 2);
    m.write_bytes(ids, &[0; 16]).unwrap();
    let base = m.allocate_scratch(544).unwrap();
    let put = |m: &mut GuestMemory, off: u64, vals: &[f32]| {
        for (i, v) in vals.iter().enumerate() {
            m.write_u32(base + off + 4 * i as u64, v.to_bits()).unwrap();
        }
    };
    let id = [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
    ];
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 0, &[1., 1., 0., 0.]);
    put(&mut m, 16, &[1.; 4]);
    put(&mut m, 48, &[-100., -100., 100., 100.]);
    msg!(enc, "setVertexBytes:length:atIndex:", base, 80, 0);
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 96, &[4., 4.]);
    msg!(enc, "setVertexBytes:length:atIndex:", base, 104, 1);
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 0, &id);
    msg!(enc, "setVertexBytes:length:atIndex:", base, 64, 2);
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 80, &[1.]);
    put(&mut m, 100, &[1.]);
    put(&mut m, 272, &id);
    msg!(enc, "setVertexBytes:length:atIndex:", base, 336, 3);
    put(&mut m, 0, &[-100., -100., 100., 100.]);
    msg!(enc, "setFragmentBytes:length:atIndex:", base, 16, 0);
    let vb = msg!(dev, "newBufferWithLength:options:", 304, 0);
    let vp = msg!(vb, "contents");
    for (i, (x, y)) in [(-1f32, -1f32), (1., -1.), (-1., 1.), (1., 1.)]
        .into_iter()
        .enumerate()
    {
        let off = vp + 76 * i as u64;
        m.write_bytes(off, &[0; 76]).unwrap();
        for (j, val) in [x, y, 0.5].into_iter().enumerate() {
            m.write_u32(off + 4 * j as u64, val.to_bits()).unwrap();
        }
        m.write_bytes(off + 40, &[255; 4]).unwrap();
        m.write_u32(off + 44, 0.25f32.to_bits()).unwrap();
        m.write_u32(off + 60, 0.75f32.to_bits()).unwrap();
    }
    msg!(enc, "setVertexBuffer:offset:atIndex:", vb, 0, 8);
    let ib = msg!(dev, "newBufferWithLength:options:", 12, 0);
    let ip = msg!(ib, "contents");
    m.write_bytes(ip, &[0, 0, 1, 0, 2, 0, 2, 0, 1, 0, 3, 0])
        .unwrap();
    msg!(
        enc,
        "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:",
        3,
        6,
        0,
        ib,
        0
    );
    msg!(enc, "endEncoding");
    // Uniform snapshots must survive stack reuse, and real texture contents
    // are looked up at command-buffer execution, as in the other shader paths.
    m.write_bytes(base, &[0; 544]).unwrap();
    msg!(cmd, "commit");
    assert_eq!(msg!(cmd, "status"), 4);
    let (_, pixels) = g.metal.textures.rgba(dst).unwrap();
    for px in pixels.chunks_exact(4) {
        for (&value, want) in px.iter().zip([64u8, 128, 192, 128]) {
            assert!(value.abs_diff(want) <= 1, "wrong shaded output {px:?}");
        }
    }
}

#[test]
fn ssd_pipeline_binds_three_textures_with_permuted_sampler_slots() {
    let mut g = FrameworkState::new();
    let mut m = GuestMemory::new();
    let dev = g.objc.alloc_object("MTLDevice");
    g.metal.device = Some(dev);
    let obj = |g: &mut FrameworkState, n: &str| g.objc.alloc_object(n);
    let src = obj(&mut g, "MTLTexture");
    let src2 = obj(&mut g, "MTLTexture");
    let src3 = obj(&mut g, "MTLTexture");
    let dst = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(src, 1, 1, 70);
    g.metal.textures.drawable(src2, 1, 1, 70);
    assert!(g.metal.textures.clear(src2, [64, 128, 192, 64]));
    g.metal.textures.drawable(src3, 1, 1, 70);
    assert!(g.metal.textures.clear(src3, [0, 0, 255, 255]));
    g.metal.textures.drawable(dst, 4, 4, 70);
    assert!(g.metal.textures.clear(src, [64, 128, 192, 255]));
    assert!(g.metal.textures.clear(dst, [0; 4]));
    let v = obj(&mut g, "MTLFunction");
    let f = obj(&mut g, "MTLFunction");
    g.metal
        .programs
        .functions
        .insert(v, ("vert".into(), Stage::SdfVertex));
    g.metal
        .programs
        .functions
        .insert(f, ("frag".into(), Stage::SdfFragment(false)));
    macro_rules! msg{($id:expr,$sel:expr $(,$arg:expr)* $(,)?)=>{call(&mut g,&mut m,$id,$sel,&[$($arg),*])}}
    let vd = obj(&mut g, "MTLVertexDescriptor");
    let attribs = msg!(vd, "attributes");
    let layouts = msg!(vd, "layouts");
    let stream = msg!(layouts, "objectAtIndexedSubscript:", 8);
    msg!(stream, "setStride:", 76);
    for (i, (fmt, off)) in [(30, 0), (9, 40), (31, 44), (31, 60)]
        .into_iter()
        .enumerate()
    {
        let a = msg!(attribs, "objectAtIndexedSubscript:", i as u64);
        msg!(a, "setFormat:", fmt);
        msg!(a, "setBufferIndex:", 8);
        msg!(a, "setOffset:", off);
    }
    let desc = obj(&mut g, "MTLRenderPipelineDescriptor");
    msg!(desc, "setVertexFunction:", v);
    msg!(desc, "setFragmentFunction:", f);
    msg!(desc, "setVertexDescriptor:", vd);
    let arr = msg!(desc, "colorAttachments");
    let ac = msg!(arr, "objectAtIndexedSubscript:", 0);
    msg!(ac, "setPixelFormat:", 70);
    let pso = msg!(dev, "newRenderPipelineStateWithDescriptor:error:", desc, 0);
    assert_ne!(pso, 0);
    assert_eq!(g.metal.programs.ui.psos[&pso].attrs.len(), 4);
    let pass = obj(&mut g, "MTLRenderPassDescriptor");
    let colors = msg!(pass, "colorAttachments");
    let ac = msg!(colors, "objectAtIndexedSubscript:", 0);
    msg!(ac, "setTexture:", dst);
    msg!(ac, "setStoreAction:", 1);
    let q = msg!(dev, "newCommandQueue");
    let cmd = msg!(q, "commandBuffer");
    let enc = msg!(cmd, "renderCommandEncoderWithDescriptor:", pass);
    msg!(enc, "setRenderPipelineState:", pso);
    let ids = m.allocate_scratch(24).unwrap();
    m.write_u64(ids, src).unwrap();
    m.write_u64(ids + 8, src2).unwrap();
    m.write_u64(ids + 16, src3).unwrap();
    msg!(enc, "setFragmentTextures:withRange:", ids, 0, 3);
    let sd = obj(&mut g, "MTLSamplerDescriptor");
    let ss = msg!(dev, "newSamplerStateWithDescriptor:", sd);
    msg!(sd, "setMinFilter:", 1);
    msg!(sd, "setMagFilter:", 1);
    let ss2 = msg!(dev, "newSamplerStateWithDescriptor:", sd);
    msg!(sd, "setSAddressMode:", 2);
    let ss3 = msg!(dev, "newSamplerStateWithDescriptor:", sd);
    m.write_u64(ids, ss).unwrap();
    m.write_u64(ids + 8, ss2).unwrap();
    m.write_u64(ids + 16, ss3).unwrap();
    msg!(enc, "setFragmentSamplerStates:withRange:", ids, 0, 3);
    m.write_bytes(ids, &[0; 24]).unwrap();
    let base = m.allocate_scratch(544).unwrap();
    let put = |m: &mut GuestMemory, off: u64, vals: &[f32]| {
        for (i, v) in vals.iter().enumerate() {
            m.write_u32(base + off + 4 * i as u64, v.to_bits()).unwrap();
        }
    };
    let id = [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
    ];
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 88, &[1.]);
    put(&mut m, 112, &[-100., -100., 100., 100.]);
    put(&mut m, 128, &[1., 1., 0., 0.]);
    put(&mut m, 144, &[1., 1., 0., 0.]);
    msg!(enc, "setVertexBytes:length:atIndex:", base, 160, 0);
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 0, &id);
    msg!(enc, "setVertexBytes:length:atIndex:", base, 64, 2);
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 272, &id);
    msg!(enc, "setVertexBytes:length:atIndex:", base, 336, 3);
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 16, &[1.; 4]);
    put(&mut m, 48, &[1.; 4]);
    put(&mut m, 64, &[0., 1., 4., 6., 0.]);
    msg!(enc, "setFragmentBytes:length:atIndex:", base, 84, 0);
    m.write_bytes(base, &[0; 544]).unwrap();
    msg!(enc, "setFragmentBytes:length:atIndex:", base, 8, 1);
    let vb = msg!(dev, "newBufferWithLength:options:", 304, 0);
    let vp = msg!(vb, "contents");
    for (i, (x, y)) in [(-1f32, -1f32), (1., -1.), (-1., 1.), (1., 1.)]
        .into_iter()
        .enumerate()
    {
        let off = vp + 76 * i as u64;
        m.write_bytes(off, &[0; 76]).unwrap();
        for (j, val) in [x, y, 0.5].into_iter().enumerate() {
            m.write_u32(off + 4 * j as u64, val.to_bits()).unwrap();
        }
        m.write_bytes(off + 40, &[255; 4]).unwrap();
        m.write_u32(off + 44, 0.25f32.to_bits()).unwrap();
        m.write_u32(off + 48, ((y + 1.) * 0.5).to_bits()).unwrap();
        m.write_u32(off + 60, 0.75f32.to_bits()).unwrap();
    }
    msg!(enc, "setVertexBuffer:offset:atIndex:", vb, 0, 8);
    let ib = msg!(dev, "newBufferWithLength:options:", 12, 0);
    let ip = msg!(ib, "contents");
    m.write_bytes(ip, &[0, 0, 1, 0, 2, 0, 2, 0, 1, 0, 3, 0])
        .unwrap();
    msg!(
        enc,
        "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:",
        3,
        6,
        0,
        ib,
        0
    );
    let draw = g.metal.commands[&cmd]
        .work
        .iter()
        .find_map(|work| {
            if let Blit::Canvas(draw) | Blit::GpuCanvas(_, draw) = work {
                Some(draw)
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(draw.sampler.s, 2);
    assert_eq!(draw.sampler2.unwrap().mag, 0);
    assert_eq!(draw.sampler3.unwrap().mag, 1);
    assert_eq!(draw.sampler3.unwrap().s, 0);
    msg!(enc, "endEncoding");
    // Uniform snapshots must survive stack reuse, and real texture contents
    // are looked up at command-buffer execution, as in the other shader paths.
    m.write_bytes(base, &[0; 544]).unwrap();
    msg!(cmd, "commit");
    assert_eq!(msg!(cmd, "status"), 4);
    let (_, pixels) = g.metal.textures.rgba(dst).unwrap();
    for px in pixels.chunks_exact(4) {
        for (&value, want) in px.iter().zip([16u8, 32, 48, 64]) {
            assert!(value.abs_diff(want) <= 1, "wrong shaded output {px:?}");
        }
    }
}

#[test]
fn ordinary_distance_pipeline_uses_five_bound_attributes_and_vertex_scale() {
    let mut g = FrameworkState::new();
    let mut m = GuestMemory::new();
    let dev = g.objc.alloc_object("MTLDevice");
    g.metal.device = Some(dev);
    let obj = |g: &mut FrameworkState, n: &str| g.objc.alloc_object(n);
    let src = obj(&mut g, "MTLTexture");
    let src2 = obj(&mut g, "MTLTexture");
    let src3 = obj(&mut g, "MTLTexture");
    let dst = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(src, 1, 1, 70);
    g.metal.textures.drawable(src2, 1, 1, 70);
    assert!(g.metal.textures.clear(src2, [64, 128, 192, 64]));
    g.metal.textures.drawable(src3, 1, 1, 70);
    assert!(g.metal.textures.clear(src3, [0, 0, 255, 255]));
    g.metal.textures.drawable(dst, 4, 4, 70);
    assert!(g.metal.textures.clear(src, [64, 128, 192, 255]));
    assert!(g.metal.textures.clear(dst, [0; 4]));
    let v = obj(&mut g, "MTLFunction");
    let f = obj(&mut g, "MTLFunction");
    g.metal
        .programs
        .functions
        .insert(v, ("vert".into(), Stage::DistanceVertex));
    g.metal
        .programs
        .functions
        .insert(f, ("frag".into(), Stage::DistanceFragment(false)));
    macro_rules! msg{($id:expr,$sel:expr $(,$arg:expr)* $(,)?)=>{call(&mut g,&mut m,$id,$sel,&[$($arg),*])}}
    let vd = obj(&mut g, "MTLVertexDescriptor");
    let attribs = msg!(vd, "attributes");
    let layouts = msg!(vd, "layouts");
    let stream = msg!(layouts, "objectAtIndexedSubscript:", 8);
    msg!(stream, "setStride:", 76);
    for (i, (fmt, off)) in [(30, 0), (30, 12), (9, 40), (31, 44), (31, 60)]
        .into_iter()
        .enumerate()
    {
        let a = msg!(attribs, "objectAtIndexedSubscript:", i as u64);
        msg!(a, "setFormat:", fmt);
        msg!(a, "setBufferIndex:", 8);
        msg!(a, "setOffset:", off);
    }
    let desc = obj(&mut g, "MTLRenderPipelineDescriptor");
    msg!(desc, "setVertexFunction:", v);
    msg!(desc, "setFragmentFunction:", f);
    msg!(desc, "setVertexDescriptor:", vd);
    let arr = msg!(desc, "colorAttachments");
    let ac = msg!(arr, "objectAtIndexedSubscript:", 0);
    msg!(ac, "setPixelFormat:", 70);
    let pso = msg!(dev, "newRenderPipelineStateWithDescriptor:error:", desc, 0);
    assert_ne!(pso, 0);
    assert_eq!(g.metal.programs.ui.psos[&pso].attrs.len(), 5);
    let pass = obj(&mut g, "MTLRenderPassDescriptor");
    let colors = msg!(pass, "colorAttachments");
    let ac = msg!(colors, "objectAtIndexedSubscript:", 0);
    msg!(ac, "setTexture:", dst);
    msg!(ac, "setStoreAction:", 1);
    let q = msg!(dev, "newCommandQueue");
    let cmd = msg!(q, "commandBuffer");
    let enc = msg!(cmd, "renderCommandEncoderWithDescriptor:", pass);
    msg!(enc, "setRenderPipelineState:", pso);
    let ids = m.allocate_scratch(24).unwrap();
    m.write_u64(ids, src).unwrap();
    m.write_u64(ids + 8, src2).unwrap();
    m.write_u64(ids + 16, src3).unwrap();
    msg!(enc, "setFragmentTextures:withRange:", ids, 0, 3);
    let sd = obj(&mut g, "MTLSamplerDescriptor");
    let ss = msg!(dev, "newSamplerStateWithDescriptor:", sd);
    msg!(sd, "setMinFilter:", 1);
    msg!(sd, "setMagFilter:", 1);
    let ss2 = msg!(dev, "newSamplerStateWithDescriptor:", sd);
    msg!(sd, "setSAddressMode:", 2);
    let ss3 = msg!(dev, "newSamplerStateWithDescriptor:", sd);
    m.write_u64(ids, ss).unwrap();
    m.write_u64(ids + 8, ss2).unwrap();
    m.write_u64(ids + 16, ss3).unwrap();
    msg!(enc, "setFragmentSamplerStates:withRange:", ids, 0, 3);
    m.write_bytes(ids, &[0; 24]).unwrap();
    let base = m.allocate_scratch(544).unwrap();
    let put = |m: &mut GuestMemory, off: u64, vals: &[f32]| {
        for (i, v) in vals.iter().enumerate() {
            m.write_u32(base + off + 4 * i as u64, v.to_bits()).unwrap();
        }
    };
    let id = [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
    ];
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 88, &[1.]);
    put(&mut m, 112, &[-100., -100., 100., 100.]);
    put(&mut m, 136, &[6., 1., 1., 0.5, 0.]);
    put(&mut m, 160, &[1., 1., 0., 0.]);
    put(&mut m, 176, &[1., 1., 0., 0.]);
    msg!(enc, "setVertexBytes:length:atIndex:", base, 200, 0);
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 96, &[4., 4.]);
    msg!(enc, "setVertexBytes:length:atIndex:", base, 104, 1);
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 0, &id);
    put(&mut m, 64, &id);
    msg!(enc, "setVertexBytes:length:atIndex:", base, 128, 2);
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 80, &id);
    put(&mut m, 272, &id);
    msg!(enc, "setVertexBytes:length:atIndex:", base, 336, 3);
    m.write_bytes(base, &[0; 544]).unwrap();
    put(&mut m, 16, &[1.; 4]);
    put(&mut m, 48, &[1.; 4]);
    put(&mut m, 64, &[0., 1.]);
    msg!(enc, "setFragmentBytes:length:atIndex:", base, 72, 0);
    m.write_bytes(base, &[0; 544]).unwrap();
    msg!(enc, "setFragmentBytes:length:atIndex:", base, 8, 1);
    let vb = msg!(dev, "newBufferWithLength:options:", 304, 0);
    let vp = msg!(vb, "contents");
    for (i, (x, y)) in [(-1f32, -1f32), (1., -1.), (-1., 1.), (1., 1.)]
        .into_iter()
        .enumerate()
    {
        let off = vp + 76 * i as u64;
        m.write_bytes(off, &[0; 76]).unwrap();
        for (j, val) in [x, y, 0.5].into_iter().enumerate() {
            m.write_u32(off + 4 * j as u64, val.to_bits()).unwrap();
        }
        m.write_u32(off + 20, 1f32.to_bits()).unwrap();
        m.write_u32(off + 56, 1f32.to_bits()).unwrap();
        m.write_bytes(off + 40, &[255; 4]).unwrap();
        m.write_u32(off + 44, 0.25f32.to_bits()).unwrap();
        m.write_u32(off + 48, ((y + 1.) * 0.5).to_bits()).unwrap();
        m.write_u32(off + 60, 0.75f32.to_bits()).unwrap();
    }
    msg!(enc, "setVertexBuffer:offset:atIndex:", vb, 0, 8);
    let ib = msg!(dev, "newBufferWithLength:options:", 12, 0);
    let ip = msg!(ib, "contents");
    m.write_bytes(ip, &[0, 0, 1, 0, 2, 0, 2, 0, 1, 0, 3, 0])
        .unwrap();
    msg!(
        enc,
        "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:",
        3,
        6,
        0,
        ib,
        0
    );
    let draw = g.metal.commands[&cmd]
        .work
        .iter()
        .find_map(|work| {
            if let Blit::Canvas(draw) | Blit::GpuCanvas(_, draw) = work {
                Some(draw)
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(draw.sampler.s, 2);
    assert_eq!(draw.sampler2.unwrap().mag, 0);
    assert_eq!(draw.sampler3.unwrap().mag, 1);
    assert_eq!(draw.sampler3.unwrap().s, 0);
    msg!(enc, "endEncoding");
    // Uniform snapshots must survive stack reuse, and real texture contents
    // are looked up at command-buffer execution, as in the other shader paths.
    m.write_bytes(base, &[0; 544]).unwrap();
    msg!(cmd, "commit");
    assert_eq!(msg!(cmd, "status"), 4);
    let (_, pixels) = g.metal.textures.rgba(dst).unwrap();
    for px in pixels.chunks_exact(4) {
        for (&value, want) in px.iter().zip([16u8, 32, 48, 64]) {
            assert!(value.abs_diff(want) <= 1, "wrong shaded output {px:?}");
        }
    }
}

#[test]
fn instanced_shadow_two_distinct_real_matrix_records_and_depth_pixels() {
    let mut g = FrameworkState::new();
    let mut m = GuestMemory::new();
    let dev = g.objc.alloc_object("MTLDevice");
    g.metal.device = Some(dev);
    let obj = |g: &mut FrameworkState, n: &str| g.objc.alloc_object(n);
    macro_rules! msg{($id:expr,$sel:expr $(,$arg:expr)* $(,)?)=>{call(&mut g,&mut m,$id,$sel,&[$($arg),*])}}
    let lib = obj(&mut g, "MTLLibrary");
    g.metal.programs.libraries.insert(
        lib,
        (
            "xlatMtlMain".into(),
            Stage::ShadowVertex(shadow::Layout::GraphInstanced(None)),
        ),
    );
    let name = g.ns_string("xlatMtlMain".into());
    let constants = obj(&mut g, "MTLFunctionConstantValues");
    let base = m.allocate_scratch(512).unwrap();
    assert_eq!(
        msg!(
            lib,
            "newFunctionWithName:constantValues:error:",
            name,
            constants,
            0
        ),
        0
    );
    m.write_bytes(base, &[1]).unwrap();
    msg!(constants, "setConstantValue:type:atIndex:", base, 53, 4);
    let v = msg!(
        lib,
        "newFunctionWithName:constantValues:error:",
        name,
        constants,
        0
    );
    assert_ne!(v, 0);
    let f = obj(&mut g, "MTLFunction");
    g.metal
        .programs
        .functions
        .insert(f, ("frag".into(), Stage::ShadowFragment));
    let vd = obj(&mut g, "MTLVertexDescriptor");
    let attribs = msg!(vd, "attributes");
    let layouts = msg!(vd, "layouts");
    let stream = msg!(layouts, "objectAtIndexedSubscript:", 8);
    msg!(stream, "setStride:", 24);
    for (i, off) in [0, 12].into_iter().enumerate() {
        let a = msg!(attribs, "objectAtIndexedSubscript:", i as u64);
        msg!(a, "setFormat:", 30);
        msg!(a, "setBufferIndex:", 8);
        msg!(a, "setOffset:", off);
    }
    let desc = obj(&mut g, "MTLRenderPipelineDescriptor");
    msg!(desc, "setVertexFunction:", v);
    msg!(desc, "setFragmentFunction:", f);
    msg!(desc, "setVertexDescriptor:", vd);
    msg!(desc, "setDepthAttachmentPixelFormat:", 250);
    let pso = msg!(dev, "newRenderPipelineStateWithDescriptor:error:", desc, 0);
    assert_ne!(pso, 0);
    let pass = obj(&mut g, "MTLRenderPassDescriptor");
    let depth = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(depth, 4, 4, 250);
    let da = msg!(pass, "depthAttachment");
    msg!(da, "setTexture:", depth);
    msg!(da, "setLoadAction:", 2);
    msg!(da, "setStoreAction:", 1);
    let q = msg!(dev, "newCommandQueue");
    let cmd = msg!(q, "commandBuffer");
    let e = msg!(cmd, "renderCommandEncoderWithDescriptor:", pass);
    msg!(e, "setRenderPipelineState:", pso);
    let dd = obj(&mut g, "MTLDepthStencilDescriptor");
    msg!(dd, "setDepthWriteEnabled:", 1);
    let ds = msg!(dev, "newDepthStencilStateWithDescriptor:", dd);
    msg!(e, "setDepthStencilState:", ds);
    let id = [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
    ];
    let write = |m: &mut GuestMemory, off: u64, vals: &[f32]| {
        for (i, v) in vals.iter().enumerate() {
            m.write_u32(base + off + 4 * i as u64, v.to_bits()).unwrap();
        }
    };
    m.write_bytes(base, &[0; 512]).unwrap();
    write(&mut m, 0, &id);
    write(&mut m, 80, &[0., 0., 1.]);
    msg!(e, "setVertexBytes:length:atIndex:", base, 92, 0);
    m.write_bytes(base, &[0; 512]).unwrap();
    msg!(e, "setVertexBytes:length:atIndex:", base, 8, 1);
    // Two objects with independent model transforms, each a half-screen quad.
    for (i, (x, z)) in [(-0.5f32, 0.25f32), (0.5, 0.75)].into_iter().enumerate() {
        let off = 128 * i as u64;
        write(&mut m, off, &id);
        write(&mut m, off, &[0.5]);
        write(&mut m, off + 48, &[x, 0., z, 1.]);
        write(&mut m, off + 64, &id);
    }
    msg!(e, "setVertexBytes:length:atIndex:", base, 256, 2);
    let vb = msg!(dev, "newBufferWithLength:options:", 96, 0);
    let vp = msg!(vb, "contents");
    for (i, (x, y)) in [(-1f32, -1f32), (1., -1.), (-1., 1.), (1., 1.)]
        .into_iter()
        .enumerate()
    {
        for (j, v) in [x, y, 0., 0., 0., 1.].into_iter().enumerate() {
            m.write_u32(vp + 24 * i as u64 + 4 * j as u64, v.to_bits())
                .unwrap();
        }
    }
    msg!(e, "setVertexBuffer:offset:atIndex:", vb, 0, 8);
    let ib = msg!(dev, "newBufferWithLength:options:", 12, 0);
    let ip = msg!(ib, "contents");
    m.write_bytes(ip, &[0, 0, 1, 0, 2, 0, 2, 0, 1, 0, 3, 0])
        .unwrap();
    msg!(
        e,
        "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:",
        3,
        6,
        0,
        ib,
        0,
        2
    );
    msg!(e, "endEncoding");
    msg!(cmd, "commit");
    assert_eq!(msg!(cmd, "status"), 4);
    m.write_bytes(base, &[0; 96]).unwrap();
    for (off, n) in [(24, 4), (32, 4), (40, 1)] {
        m.write_u64(base + off, n).unwrap();
    }
    msg!(
        depth,
        "getBytes:bytesPerRow:fromRegion:mipmapLevel:",
        base + 64,
        8,
        base,
        0
    );
    assert_eq!(
        m.read_bytes(base + 64, 32).unwrap(),
        [0, 64, 0, 64, 255, 191, 255, 191].repeat(4)
    );
}

#[test]
fn live_color_graph_instanced_pipeline_samples_real_cube_depth_and_cookies() {
    world_graph_fixture(false)
}
#[test]
fn live_self_illum_instanced_pipeline_needs_no_shadow_and_uses_actual_emission() {
    world_graph_fixture(true)
}
fn world_graph_fixture(self_illum: bool) {
    let mut g = FrameworkState::new();
    let mut m = GuestMemory::new();
    let dev = g.objc.alloc_object("MTLDevice");
    g.metal.device = Some(dev);
    let obj = |g: &mut FrameworkState, n: &str| g.objc.alloc_object(n);
    macro_rules! msg{($id:expr,$sel:expr $(,$arg:expr)* $(,)?)=>{call(&mut g,&mut m,$id,$sel,&[$($arg),*])}}
    let dst = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(dst, 4, 4, 70);
    assert!(g.metal.textures.clear(dst, [0; 4]));
    let region = m.allocate_scratch(64).unwrap();
    for (i, v) in [0, 0, 0, 1, 1, 1].into_iter().enumerate() {
        m.write_u64(region + 8 * i as u64, v).unwrap();
    }
    let texdesc = obj(&mut g, "MTLTextureDescriptor");
    msg!(texdesc, "setTextureType:", 5);
    let cube = msg!(dev, "newTextureWithDescriptor:", texdesc);
    assert_ne!(cube, 0);
    m.write_bytes(region + 48, &[0, 0, 255, 255]).unwrap();
    for face in 0..6 {
        msg!(
            cube,
            "replaceRegion:mipmapLevel:slice:withBytes:bytesPerRow:bytesPerImage:",
            region,
            0,
            face,
            region + 48,
            4,
            4
        );
    }
    let shadow = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(shadow, 1, 1, 250);
    m.write_bytes(region + 48, &[0, 0]).unwrap();
    msg!(
        shadow,
        "replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
        region,
        0,
        region + 48,
        2
    );
    let cookie = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(cookie, 1, 1, 70);
    assert!(g.metal.textures.clear(cookie, [255, 0, 0, 255]));
    let atlas = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(atlas, 1, 1, 70);
    assert!(g.metal.textures.clear(atlas, [0, 255, 0, 255]));
    let v = obj(&mut g, "MTLFunction");
    g.metal.programs.functions.insert(
        v,
        (
            "vert".into(),
            if self_illum {
                Stage::WorldGraphNoShadowInstancedVertex(Some(true))
            } else {
                Stage::WorldGraphInstancedVertex(Some(true))
            },
        ),
    );
    let f = obj(&mut g, "MTLFunction");
    g.metal.programs.functions.insert(
        f,
        (
            "frag".into(),
            if self_illum {
                Stage::WorldGraphSelfIllum {
                    shadow: false,
                    cookies: true,
                }
            } else {
                Stage::WorldGraphColor(true)
            },
        ),
    );
    let va = msg!(v, "vertexAttributes");
    assert_eq!(g.arrays[&va].len(), 4);
    let vd = obj(&mut g, "MTLVertexDescriptor");
    let attribs = msg!(vd, "attributes");
    let layouts = msg!(vd, "layouts");
    let stream = msg!(layouts, "objectAtIndexedSubscript:", 8);
    msg!(stream, "setStride:", 44);
    for (i, (fmt, off)) in [(30, 0), (30, 12), (31, 24), (9, 40)]
        .into_iter()
        .enumerate()
    {
        let a = msg!(attribs, "objectAtIndexedSubscript:", i as u64);
        msg!(a, "setFormat:", fmt);
        msg!(a, "setOffset:", off);
        msg!(a, "setBufferIndex:", 8);
    }
    let desc = obj(&mut g, "MTLRenderPipelineDescriptor");
    msg!(desc, "setVertexFunction:", v);
    msg!(desc, "setFragmentFunction:", f);
    msg!(desc, "setVertexDescriptor:", vd);
    let colors = msg!(desc, "colorAttachments");
    let ac = msg!(colors, "objectAtIndexedSubscript:", 0);
    msg!(ac, "setPixelFormat:", 70);
    let pso = msg!(dev, "newRenderPipelineStateWithDescriptor:error:", desc, 0);
    assert_ne!(pso, 0);
    let pass = obj(&mut g, "MTLRenderPassDescriptor");
    let colors = msg!(pass, "colorAttachments");
    let ac = msg!(colors, "objectAtIndexedSubscript:", 0);
    msg!(ac, "setTexture:", dst);
    msg!(ac, "setStoreAction:", 1);
    let q = msg!(dev, "newCommandQueue");
    let cmd = msg!(q, "commandBuffer");
    let e = msg!(cmd, "renderCommandEncoderWithDescriptor:", pass);
    msg!(e, "setRenderPipelineState:", pso);
    let ids = m.allocate_scratch(32).unwrap();
    for (i, id) in (if self_illum {
        vec![cube, cookie, atlas]
    } else {
        vec![cube, shadow, cookie, atlas]
    })
    .into_iter()
    .enumerate()
    {
        m.write_u64(ids + 8 * i as u64, id).unwrap();
    }
    msg!(
        e,
        "setFragmentTextures:withRange:",
        ids,
        0,
        if self_illum { 3 } else { 4 }
    );
    let sd = obj(&mut g, "MTLSamplerDescriptor");
    let ss = msg!(dev, "newSamplerStateWithDescriptor:", sd);
    msg!(e, "setFragmentSamplerState:atIndex:", ss, 0);
    msg!(e, "setFragmentSamplerState:atIndex:", ss, 1);
    let id = [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
    ];
    let b = m.allocate_scratch(4096).unwrap();
    let write = |m: &mut GuestMemory, off: u64, vals: &[f32]| {
        for (i, v) in vals.iter().enumerate() {
            m.write_u32(b + off + 4 * i as u64, v.to_bits()).unwrap();
        }
    };
    let clear = |m: &mut GuestMemory| m.write_bytes(b, &[0; 4096]).unwrap();
    clear(&mut m);
    write(&mut m, 0, &id);
    msg!(e, "setVertexBytes:length:atIndex:", b, 64, 0);
    clear(&mut m);
    msg!(e, "setVertexBytes:length:atIndex:", b, 8, 1);
    clear(&mut m);
    for (i, x) in [-0.5f32, 0.5].into_iter().enumerate() {
        let off = i as u64 * 144;
        write(&mut m, off, &id);
        write(&mut m, off, &[0.5]);
        write(&mut m, off + 48, &[x, 0., 0., 1.]);
        write(&mut m, off + 64, &id);
    }
    msg!(e, "setVertexBytes:length:atIndex:", b, 288, 2);
    clear(&mut m);
    write(&mut m, 112 + 44, &[0.25]);
    msg!(e, "setVertexBytes:length:atIndex:", b, 224, 3);
    clear(&mut m);
    write(&mut m, 0, &id);
    write(&mut m, 0, &[0.5]);
    write(&mut m, 20, &[0.5]);
    write(&mut m, 48, &[0.5, 0.5, 0., 1.]);
    if !self_illum {
        msg!(e, "setVertexBytes:length:atIndex:", b, 64, 4);
    }
    clear(&mut m);
    write(&mut m, 16, &[0., 0., 1., 0.]);
    write(&mut m, 32, &[0.5, 0.5, 0.5, 1.]);
    write(&mut m, 48, &[1.]);
    write(&mut m, 92, &[1.]);
    write(&mut m, 136, &[1.]);
    msg!(e, "setFragmentBytes:length:atIndex:", b, 140, 0);
    clear(&mut m);
    write(&mut m, 48, &[0., 0., 1., 0.]);
    write(&mut m, 560, &[1.; 4]);
    write(&mut m, 1072, &[0., 0., 0., 1.]);
    write(&mut m, 1584, &[0., 0., 1., 0.]);
    msg!(e, "setFragmentBytes:length:atIndex:", b, 2048, 1);
    clear(&mut m);
    write(&mut m, 180, &[1., 1.]);
    write(&mut m, 192, &[3.]);
    write(&mut m, 240, &[1., 1., 0., 0.]);
    msg!(e, "setFragmentBytes:length:atIndex:", b, 256, 2);
    clear(&mut m);
    write(&mut m, 432, &[1., 0., 0., 0.]);
    if !self_illum {
        msg!(e, "setFragmentBytes:length:atIndex:", b, 448, 3);
    }
    clear(&mut m);
    write(&mut m, 0, &id);
    m.write_u32(b + 64, 8).unwrap();
    write(&mut m, 80 + 64 * 3, &id);
    write(&mut m, 2128 + 16 * 3, &[1., 1., 0., 0.]);
    write(&mut m, 2640 + 4 * 3, &[1.]);
    msg!(
        e,
        "setFragmentBytes:length:atIndex:",
        b,
        2768,
        if self_illum { 3 } else { 4 }
    );
    clear(&mut m);
    write(&mut m, 0, &[1.; 4]);
    if self_illum {
        write(&mut m, 16, &[0.125]);
    }
    msg!(
        e,
        "setFragmentBytes:length:atIndex:",
        b,
        if self_illum { 20 } else { 16 },
        if self_illum { 4 } else { 5 }
    );
    let vb = msg!(dev, "newBufferWithLength:options:", 176, 0);
    let vp = msg!(vb, "contents");
    for (i, (x, y)) in [(-1f32, -1f32), (1., -1.), (-1., 1.), (1., 1.)]
        .into_iter()
        .enumerate()
    {
        for (j, v) in [x, y, 0.5, 0., 0., 1., 1., 0., 0., 1.]
            .into_iter()
            .enumerate()
        {
            m.write_u32(vp + 44 * i as u64 + 4 * j as u64, v.to_bits())
                .unwrap();
        }
        m.write_bytes(vp + 44 * i as u64 + 40, &[255; 4]).unwrap();
    }
    msg!(e, "setVertexBuffer:offset:atIndex:", vb, 0, 8);
    let ib = msg!(dev, "newBufferWithLength:options:", 12, 0);
    let ip = msg!(ib, "contents");
    m.write_bytes(ip, &[0, 0, 1, 0, 2, 0, 2, 0, 1, 0, 3, 0])
        .unwrap();
    msg!(
        e,
        "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:",
        3,
        6,
        0,
        ib,
        0,
        2
    );
    msg!(e, "endEncoding");
    clear(&mut m);
    m.write_bytes(ids, &[0; 32]).unwrap();
    msg!(cmd, "commit");
    assert_eq!(msg!(cmd, "status"), 4);
    let (_, pixels) = g.metal.textures.rgba(dst).unwrap();
    for (row_i, row) in pixels.chunks_exact(16).enumerate() {
        for (i, px) in row.chunks_exact(4).enumerate() {
            let want = if self_illum {
                if i < 2 {
                    [182u8, 255, 41, 255]
                } else {
                    [182, 255, 173, 255]
                }
            } else if i < 2 {
                [123u8, 247, 5, 255]
            } else {
                [123, 247, 137, 255]
            };
            for (&a, b) in px.iter().zip(want) {
                assert!(
                    a.abs_diff(b) <= 1,
                    "wrong world pixel row {row_i} col {i} {px:?}"
                );
            }
        }
    }
}

#[test]
fn legacy_shadow_pipeline_uses_exact_depth_bias() {
    let mut g = FrameworkState::new();
    let mut m = GuestMemory::new();
    let dev = g.objc.alloc_object("MTLDevice");
    g.metal.device = Some(dev);
    let obj = |g: &mut FrameworkState, n: &str| g.objc.alloc_object(n);
    macro_rules! msg{($id:expr,$sel:expr $(,$arg:expr)* $(,)?)=>{call(&mut g,&mut m,$id,$sel,&[$($arg),*])}}
    let base = m.allocate_scratch(512).unwrap();
    let v = obj(&mut g, "MTLFunction");
    g.metal
        .programs
        .functions
        .insert(v, ("v".into(), Stage::ShadowVertex(shadow::Layout::Legacy)));
    let f = obj(&mut g, "MTLFunction");
    g.metal
        .programs
        .functions
        .insert(f, ("f".into(), Stage::ShadowLegacyFragment));
    let vd = obj(&mut g, "MTLVertexDescriptor");
    let attribs = msg!(vd, "attributes");
    let layouts = msg!(vd, "layouts");
    let stream = msg!(layouts, "objectAtIndexedSubscript:", 8);
    msg!(stream, "setStride:", 24);
    for (i, off) in [0, 12].into_iter().enumerate() {
        let a = msg!(attribs, "objectAtIndexedSubscript:", i as u64);
        msg!(a, "setFormat:", 30);
        msg!(a, "setBufferIndex:", 8);
        msg!(a, "setOffset:", off);
    }
    let desc = obj(&mut g, "MTLRenderPipelineDescriptor");
    msg!(desc, "setVertexFunction:", v);
    msg!(desc, "setFragmentFunction:", f);
    msg!(desc, "setVertexDescriptor:", vd);
    msg!(desc, "setDepthAttachmentPixelFormat:", 250);
    let pso = msg!(dev, "newRenderPipelineStateWithDescriptor:error:", desc, 0);
    assert_ne!(pso, 0);
    let pass = obj(&mut g, "MTLRenderPassDescriptor");
    let depth = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(depth, 4, 4, 250);
    let da = msg!(pass, "depthAttachment");
    msg!(da, "setTexture:", depth);
    msg!(da, "setLoadAction:", 2);
    msg!(da, "setStoreAction:", 1);
    let q = msg!(dev, "newCommandQueue");
    let cmd = msg!(q, "commandBuffer");
    let e = msg!(cmd, "renderCommandEncoderWithDescriptor:", pass);
    msg!(e, "setRenderPipelineState:", pso);
    let dd = obj(&mut g, "MTLDepthStencilDescriptor");
    msg!(dd, "setDepthWriteEnabled:", 1);
    let ds = msg!(dev, "newDepthStencilStateWithDescriptor:", dd);
    msg!(e, "setDepthStencilState:", ds);
    let id = [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
    ];
    let write = |m: &mut GuestMemory, off: u64, vals: &[f32]| {
        for (i, v) in vals.iter().enumerate() {
            m.write_u32(base + off + 4 * i as u64, v.to_bits()).unwrap();
        }
    };
    m.write_bytes(base, &[0; 512]).unwrap();
    write(&mut m, 0, &[0., 0., 1., 0.]);
    msg!(e, "setVertexBytes:length:atIndex:", base, 16, 0);
    m.write_bytes(base, &[0; 512]).unwrap();
    write(&mut m, 80, &[-0.125, 1., 0.]);
    msg!(e, "setVertexBytes:length:atIndex:", base, 92, 1);
    m.write_bytes(base, &[0; 512]).unwrap();
    write(&mut m, 0, &id);
    write(&mut m, 64, &id);
    msg!(e, "setVertexBytes:length:atIndex:", base, 108, 2);
    m.write_bytes(base, &[0; 512]).unwrap();
    write(&mut m, 272, &id);
    msg!(e, "setVertexBytes:length:atIndex:", base, 336, 3);
    let vb = msg!(dev, "newBufferWithLength:options:", 96, 0);
    let vp = msg!(vb, "contents");
    for (i, (x, y)) in [(-1f32, -1f32), (1., -1.), (-1., 1.), (1., 1.)]
        .into_iter()
        .enumerate()
    {
        for (j, v) in [x, y, 0.5, 0., 0., 1.].into_iter().enumerate() {
            m.write_u32(vp + 24 * i as u64 + 4 * j as u64, v.to_bits())
                .unwrap();
        }
    }
    msg!(e, "setVertexBuffer:offset:atIndex:", vb, 0, 8);
    let ib = msg!(dev, "newBufferWithLength:options:", 12, 0);
    let ip = msg!(ib, "contents");
    m.write_bytes(ip, &[0, 0, 1, 0, 2, 0, 2, 0, 1, 0, 3, 0])
        .unwrap();
    msg!(
        e,
        "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:",
        3,
        6,
        0,
        ib,
        0,
        1
    );
    msg!(e, "endEncoding");
    msg!(cmd, "commit");
    assert_eq!(msg!(cmd, "status"), 4);
    m.write_bytes(base, &[0; 96]).unwrap();
    for (off, n) in [(24, 4), (32, 4), (40, 1)] {
        m.write_u64(base + off, n).unwrap();
    }
    msg!(
        depth,
        "getBytes:bytesPerRow:fromRegion:mipmapLevel:",
        base + 64,
        8,
        base,
        0
    );
    assert_eq!(m.read_bytes(base + 64, 32).unwrap(), [0, 96].repeat(16));
}

#[test]
fn simple_lit_shadow_pipeline_samples_base_depth_and_cookie_textures() {
    simple_lit_cookie_fixture(true);
}
#[test]
fn simple_lit_no_shadow_cookie_pipeline_real_bindings() {
    simple_lit_cookie_fixture(false);
    let Some(path) = std::env::var_os("WINEGLASS_COLOR_FIXTURE_LOG") else {
        return;
    };
    let log = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
    let src = log
        .split_once("[wineglass:msl-rejected] id=ef96c537fedf590d ")
        .unwrap()
        .1
        .split_once('\n')
        .unwrap()
        .1
        .split_once("\n[wineglass:msl-end]")
        .unwrap()
        .0;
    assert_eq!(
        super::super::compile(src).unwrap().1,
        Stage::SimpleLitCookieFragment
    );
}
fn simple_lit_cookie_fixture(has_shadow: bool) {
    let mut g = FrameworkState::new();
    let mut m = GuestMemory::new();
    let dev = g.objc.alloc_object("MTLDevice");
    g.metal.device = Some(dev);
    let obj = |g: &mut FrameworkState, n: &str| g.objc.alloc_object(n);
    macro_rules! msg{($id:expr,$sel:expr $(,$arg:expr)* $(,)?)=>{call(&mut g,&mut m,$id,$sel,&[$($arg),*])}}
    let dst = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(dst, 4, 4, 70);
    assert!(g.metal.textures.clear(dst, [0; 4]));
    let region = m.allocate_scratch(64).unwrap();
    for (i, v) in [0, 0, 0, 1, 1, 1].into_iter().enumerate() {
        m.write_u64(region + 8 * i as u64, v).unwrap();
    }
    let cube = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(cube, 1, 1, 70);
    assert!(g.metal.textures.clear(cube, [255, 128, 255, 128]));
    let shadow = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(shadow, 1, 1, 250);
    m.write_bytes(region + 48, &[0, 0]).unwrap();
    msg!(
        shadow,
        "replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
        region,
        0,
        region + 48,
        2
    );
    let cookie = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(cookie, 1, 1, 70);
    assert!(g.metal.textures.clear(cookie, [255, 0, 0, 255]));
    let atlas = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(atlas, 1, 1, 70);
    assert!(g.metal.textures.clear(atlas, [0, 255, 0, 255]));
    let v = obj(&mut g, "MTLFunction");
    g.metal.programs.functions.insert(
        v,
        (
            "vert".into(),
            if has_shadow {
                Stage::SimpleLitShadowVertex
            } else {
                Stage::SimpleLitVertex
            },
        ),
    );
    let f = obj(&mut g, "MTLFunction");
    g.metal.programs.functions.insert(
        f,
        (
            "frag".into(),
            if has_shadow {
                Stage::SimpleLitShadowFragment
            } else {
                Stage::SimpleLitCookieFragment
            },
        ),
    );
    let va = msg!(v, "vertexAttributes");
    assert_eq!(g.arrays[&va].len(), 3);
    let vd = obj(&mut g, "MTLVertexDescriptor");
    let attribs = msg!(vd, "attributes");
    let layouts = msg!(vd, "layouts");
    let stream = msg!(layouts, "objectAtIndexedSubscript:", 8);
    msg!(stream, "setStride:", 32);
    for (i, (fmt, off)) in [(30, 0), (30, 12), (29, 24)].into_iter().enumerate() {
        let a = msg!(attribs, "objectAtIndexedSubscript:", i as u64);
        msg!(a, "setFormat:", fmt);
        msg!(a, "setOffset:", off);
        msg!(a, "setBufferIndex:", 8);
    }
    let desc = obj(&mut g, "MTLRenderPipelineDescriptor");
    msg!(desc, "setVertexFunction:", v);
    msg!(desc, "setFragmentFunction:", f);
    msg!(desc, "setVertexDescriptor:", vd);
    let colors = msg!(desc, "colorAttachments");
    let ac = msg!(colors, "objectAtIndexedSubscript:", 0);
    msg!(ac, "setPixelFormat:", 70);
    let pso = msg!(dev, "newRenderPipelineStateWithDescriptor:error:", desc, 0);
    assert_ne!(pso, 0);
    let pass = obj(&mut g, "MTLRenderPassDescriptor");
    let colors = msg!(pass, "colorAttachments");
    let ac = msg!(colors, "objectAtIndexedSubscript:", 0);
    msg!(ac, "setTexture:", dst);
    msg!(ac, "setStoreAction:", 1);
    let q = msg!(dev, "newCommandQueue");
    let cmd = msg!(q, "commandBuffer");
    let e = msg!(cmd, "renderCommandEncoderWithDescriptor:", pass);
    msg!(e, "setRenderPipelineState:", pso);
    let ids = m.allocate_scratch(32).unwrap();
    let tex_ids = if has_shadow {
        vec![cube, shadow, cookie, atlas]
    } else {
        vec![cube, cookie, atlas]
    };
    for (i, id) in tex_ids.iter().copied().enumerate() {
        m.write_u64(ids + 8 * i as u64, id).unwrap();
    }
    msg!(
        e,
        "setFragmentTextures:withRange:",
        ids,
        0,
        tex_ids.len() as u64
    );
    let sd = obj(&mut g, "MTLSamplerDescriptor");
    let ss = msg!(dev, "newSamplerStateWithDescriptor:", sd);
    msg!(e, "setFragmentSamplerState:atIndex:", ss, 0);
    msg!(e, "setFragmentSamplerState:atIndex:", ss, 1);
    let id = [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
    ];
    let b = m.allocate_scratch(4096).unwrap();
    let write = |m: &mut GuestMemory, off: u64, vals: &[f32]| {
        for (i, v) in vals.iter().enumerate() {
            m.write_u32(b + off + 4 * i as u64, v.to_bits()).unwrap();
        }
    };
    let clear = |m: &mut GuestMemory| m.write_bytes(b, &[0; 4096]).unwrap();
    clear(&mut m);
    write(&mut m, 0, &id);
    msg!(e, "setVertexBytes:length:atIndex:", b, 64, 0);
    clear(&mut m);
    write(&mut m, 0, &id);
    write(&mut m, 64, &id);
    msg!(e, "setVertexBytes:length:atIndex:", b, 544, 1);
    clear(&mut m);
    write(&mut m, 0, &[1., 1., 0., 0.]);
    msg!(e, "setVertexBytes:length:atIndex:", b, 16, 2);
    clear(&mut m);
    write(&mut m, 0, &id);
    write(&mut m, 0, &[0.5]);
    write(&mut m, 20, &[0.5]);
    write(&mut m, 48, &[0.5, 0.5, 0., 1.]);
    if has_shadow {
        msg!(e, "setVertexBytes:length:atIndex:", b, 64, 3);
    }
    clear(&mut m);
    write(&mut m, 16, &[0., 0., 1., 0.]);
    write(&mut m, 32, &[0.5, 0.5, 0.5, 1.]);
    write(&mut m, 48, &[1.]);
    msg!(
        e,
        "setFragmentBytes:length:atIndex:",
        b,
        if has_shadow { 76 } else { 52 },
        0
    );
    clear(&mut m);
    write(&mut m, 48, &[0., 0., 1., 0.]);
    write(&mut m, 560, &[1.; 4]);
    write(&mut m, 1072, &[0., 0., 0., 1.]);
    write(&mut m, 1584, &[0., 0., 1., 0.]);
    msg!(e, "setFragmentBytes:length:atIndex:", b, 2048, 1);
    clear(&mut m);
    write(&mut m, 180, &[1., 1.]);
    write(&mut m, 192, &[3.]);
    msg!(e, "setFragmentBytes:length:atIndex:", b, 224, 2);
    clear(&mut m);
    write(&mut m, 32, &[0.5, 1., 0.25, 0.5]);
    write(&mut m, 84, &[1.]);
    msg!(e, "setFragmentBytes:length:atIndex:", b, 88, 3);
    clear(&mut m);
    write(&mut m, 432, &[1., 0., 0., 0.]);
    if has_shadow {
        msg!(e, "setFragmentBytes:length:atIndex:", b, 448, 4);
    }
    clear(&mut m);
    write(&mut m, 0, &id);
    m.write_u32(b + 64, 8).unwrap();
    write(&mut m, 80 + 64 * 3, &id);
    write(&mut m, 2128 + 16 * 3, &[1., 1., 0., 0.]);
    write(&mut m, 2640 + 4 * 3, &[1.]);
    msg!(
        e,
        "setFragmentBytes:length:atIndex:",
        b,
        2768,
        if has_shadow { 5 } else { 4 }
    );
    let vb = msg!(dev, "newBufferWithLength:options:", 128, 0);
    let vp = msg!(vb, "contents");
    for (i, (x, y)) in [(-1f32, -1f32), (1., -1.), (-1., 1.), (1., 1.)]
        .into_iter()
        .enumerate()
    {
        for (j, v) in [x, y, 0.5, 0., 0., 1., 0.5, 0.5].into_iter().enumerate() {
            m.write_u32(vp + 32 * i as u64 + 4 * j as u64, v.to_bits())
                .unwrap();
        }
    }
    msg!(e, "setVertexBuffer:offset:atIndex:", vb, 0, 8);
    let ib = msg!(dev, "newBufferWithLength:options:", 12, 0);
    let ip = msg!(ib, "contents");
    m.write_bytes(ip, &[0, 0, 1, 0, 2, 0, 2, 0, 1, 0, 3, 0])
        .unwrap();
    msg!(
        e,
        "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:",
        3,
        6,
        0,
        ib,
        0,
        1
    );
    msg!(e, "endEncoding");
    clear(&mut m);
    m.write_bytes(ids, &[0; 32]).unwrap();
    msg!(cmd, "commit");
    assert_eq!(msg!(cmd, "status"), 4);
    let (_, pixels) = g.metal.textures.rgba(dst).unwrap();
    for px in pixels.chunks_exact(4) {
        for (&a, b) in px.iter().zip([64u8, 128, 0, 64]) {
            assert!(a.abs_diff(b) <= 1, "wrong SimpleLit pixel {px:?}");
        }
    }
}

#[test]
fn diffuse_graph_samples_five_real_resources_and_tint_mix() {
    diffuse_shadow_fixture(0);
}
#[test]
fn diffuse_graph_dummy_color_shadow_only_when_proven_inactive() {
    for case in 1..=4 {
        diffuse_shadow_fixture(case);
    }
}
fn diffuse_shadow_fixture(case: u8) {
    crate::metal::ui_probe::arm();
    let mut g = FrameworkState::new();
    let mut m = GuestMemory::new();
    let dev = g.objc.alloc_object("MTLDevice");
    g.metal.device = Some(dev);
    let obj = |g: &mut FrameworkState, n: &str| g.objc.alloc_object(n);
    macro_rules! msg{($id:expr,$sel:expr $(,$arg:expr)* $(,)?)=>{call(&mut g,&mut m,$id,$sel,&[$($arg),*])}}
    let dst = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(dst, 4, 4, 70);
    assert!(g.metal.textures.clear(dst, [0; 4]));
    let region = m.allocate_scratch(64).unwrap();
    for (i, v) in [0, 0, 0, 1, 1, 1].into_iter().enumerate() {
        m.write_u64(region + 8 * i as u64, v).unwrap();
    }
    let texdesc = obj(&mut g, "MTLTextureDescriptor");
    msg!(texdesc, "setTextureType:", 5);
    let cube = msg!(dev, "newTextureWithDescriptor:", texdesc);
    assert_ne!(cube, 0);
    m.write_bytes(region + 48, &[0, 0, 255, 255]).unwrap();
    for face in 0..6 {
        msg!(
            cube,
            "replaceRegion:mipmapLevel:slice:withBytes:bytesPerRow:bytesPerImage:",
            region,
            0,
            face,
            region + 48,
            4,
            4
        );
    }
    let shadow = obj(&mut g, "MTLTexture");
    g.metal
        .textures
        .drawable(shadow, 1, 1, if case == 0 { 250 } else { 70 });
    m.write_bytes(region + 48, &[0, 0, 0, 255]).unwrap();
    msg!(
        shadow,
        "replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
        region,
        0,
        region + 48,
        if case == 0 { 2 } else { 4 }
    );
    let cookie = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(cookie, 1, 1, 70);
    assert!(g.metal.textures.clear(cookie, [255, 0, 0, 255]));
    let atlas = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(atlas, 1, 1, 70);
    assert!(g.metal.textures.clear(atlas, [0, 255, 0, 255]));
    let base_tex = obj(&mut g, "MTLTexture");
    g.metal.textures.drawable(base_tex, 1, 1, 70);
    assert!(g.metal.textures.clear(base_tex, [255, 0, 0, 255]));
    let v = obj(&mut g, "MTLFunction");
    g.metal
        .programs
        .functions
        .insert(v, ("vert".into(), Stage::WorldGraphDiffuseVertex));
    let f = obj(&mut g, "MTLFunction");
    g.metal
        .programs
        .functions
        .insert(f, ("frag".into(), Stage::WorldGraphDiffuseFragment(true)));
    let va = msg!(v, "vertexAttributes");
    assert_eq!(g.arrays[&va].len(), 4);
    let vd = obj(&mut g, "MTLVertexDescriptor");
    let attribs = msg!(vd, "attributes");
    let layouts = msg!(vd, "layouts");
    let stream = msg!(layouts, "objectAtIndexedSubscript:", 8);
    msg!(stream, "setStride:", 56);
    for (i, (fmt, off)) in [(30, 0), (30, 12), (31, 24), (31, 40)]
        .into_iter()
        .enumerate()
    {
        let a = msg!(attribs, "objectAtIndexedSubscript:", i as u64);
        msg!(a, "setFormat:", fmt);
        msg!(a, "setOffset:", off);
        msg!(a, "setBufferIndex:", 8);
    }
    let desc = obj(&mut g, "MTLRenderPipelineDescriptor");
    msg!(desc, "setVertexFunction:", v);
    msg!(desc, "setFragmentFunction:", f);
    msg!(desc, "setVertexDescriptor:", vd);
    let colors = msg!(desc, "colorAttachments");
    let ac = msg!(colors, "objectAtIndexedSubscript:", 0);
    msg!(ac, "setPixelFormat:", 70);
    let pso = msg!(dev, "newRenderPipelineStateWithDescriptor:error:", desc, 0);
    assert_ne!(pso, 0);
    let pass = obj(&mut g, "MTLRenderPassDescriptor");
    let colors = msg!(pass, "colorAttachments");
    let ac = msg!(colors, "objectAtIndexedSubscript:", 0);
    msg!(ac, "setTexture:", dst);
    msg!(ac, "setStoreAction:", 1);
    let q = msg!(dev, "newCommandQueue");
    let cmd = msg!(q, "commandBuffer");
    let e = msg!(cmd, "renderCommandEncoderWithDescriptor:", pass);
    msg!(e, "setRenderPipelineState:", pso);
    let ids = m.allocate_scratch(40).unwrap();
    for (i, id) in [cube, shadow, cookie, atlas, base_tex]
        .into_iter()
        .enumerate()
    {
        m.write_u64(ids + 8 * i as u64, id).unwrap();
    }
    msg!(e, "setFragmentTextures:withRange:", ids, 0, 5);
    let sd = obj(&mut g, "MTLSamplerDescriptor");
    let ss = msg!(dev, "newSamplerStateWithDescriptor:", sd);
    msg!(e, "setFragmentSamplerState:atIndex:", ss, 0);
    msg!(e, "setFragmentSamplerState:atIndex:", ss, 1);
    msg!(e, "setFragmentSamplerState:atIndex:", ss, 2);
    let id = [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
    ];
    let b = m.allocate_scratch(4096).unwrap();
    let write = |m: &mut GuestMemory, off: u64, vals: &[f32]| {
        for (i, v) in vals.iter().enumerate() {
            m.write_u32(b + off + 4 * i as u64, v.to_bits()).unwrap();
        }
    };
    let clear = |m: &mut GuestMemory| m.write_bytes(b, &[0; 4096]).unwrap();
    clear(&mut m);
    write(&mut m, 0, &id);
    msg!(e, "setVertexBytes:length:atIndex:", b, 64, 0);
    clear(&mut m);
    write(&mut m, 0, &id);
    write(&mut m, 64, &id);
    msg!(e, "setVertexBytes:length:atIndex:", b, 540, 1);
    clear(&mut m);
    write(&mut m, 0, &id);
    write(&mut m, 0, &[0.5]);
    write(&mut m, 20, &[0.5]);
    write(&mut m, 48, &[0.5, 0.5, 0., 1.]);
    if case == 4 {
        write(&mut m, 40, &[0.]);
    }
    msg!(e, "setVertexBytes:length:atIndex:", b, 64, 2);
    clear(&mut m);
    write(&mut m, 16, &[0., 0., 1., 0.]);
    write(&mut m, 32, &[0.5, 0.5, 0.5, 1.]);
    write(&mut m, 48, &[1.]);
    write(&mut m, 92, &[1.]);
    write(&mut m, 136, &[1.]);
    msg!(e, "setFragmentBytes:length:atIndex:", b, 140, 0);
    clear(&mut m);
    write(&mut m, 48, &[0., 0., 1., 0.]);
    write(&mut m, 560, &[1.; 4]);
    write(&mut m, 1072, &[0., 0., 0., 1.]);
    write(&mut m, 1584, &[0., 0., 1., 0.]);
    msg!(e, "setFragmentBytes:length:atIndex:", b, 2048, 1);
    clear(&mut m);
    write(&mut m, 180, &[1., 1.]);
    write(&mut m, 192, &[3.]);
    write(&mut m, 240, &[1., 1., 0., 0.]);
    msg!(e, "setFragmentBytes:length:atIndex:", b, 256, 2);
    clear(&mut m);
    write(
        &mut m,
        432,
        &[
            if case == 1 { 0. } else { 1. },
            0.,
            0.,
            if case == 3 { 1. } else { 0. },
        ],
    );
    msg!(e, "setFragmentBytes:length:atIndex:", b, 448, 3);
    clear(&mut m);
    write(&mut m, 0, &id);
    m.write_u32(b + 64, 8).unwrap();
    write(&mut m, 80 + 64 * 3, &id);
    write(&mut m, 2128 + 16 * 3, &[1., 1., 0., 0.]);
    write(&mut m, 2640 + 4 * 3, &[1.]);
    msg!(e, "setFragmentBytes:length:atIndex:", b, 2768, 4);
    clear(&mut m);
    write(&mut m, 16, &[0., 0., 1., 0.25]);
    msg!(e, "setFragmentBytes:length:atIndex:", b, 32, 5);
    let vb = msg!(dev, "newBufferWithLength:options:", 224, 0);
    let vp = msg!(vb, "contents");
    for (i, (x, y)) in [(-1f32, -1f32), (1., -1.), (-1., 1.), (1., 1.)]
        .into_iter()
        .enumerate()
    {
        for (j, v) in [x, y, 0.5, 0., 0., 1., 1., 0., 0., 1., 0.5, 0.5, 0., 0.]
            .into_iter()
            .enumerate()
        {
            m.write_u32(vp + 56 * i as u64 + 4 * j as u64, v.to_bits())
                .unwrap();
        }
    }
    msg!(e, "setVertexBuffer:offset:atIndex:", vb, 0, 8);
    let ib = msg!(dev, "newBufferWithLength:options:", 12, 0);
    let ip = msg!(ib, "contents");
    m.write_bytes(ip, &[0, 0, 1, 0, 2, 0, 2, 0, 1, 0, 3, 0])
        .unwrap();
    msg!(
        e,
        "drawIndexedPrimitives:indexCount:indexType:indexBuffer:indexBufferOffset:instanceCount:",
        3,
        6,
        0,
        ib,
        0,
        1
    );
    msg!(e, "endEncoding");
    clear(&mut m);
    m.write_bytes(ids, &[0; 40]).unwrap();
    msg!(cmd, "commit");
    assert_eq!(
        msg!(cmd, "status"),
        if case == 2 { 5 } else { 4 },
        "shadow case {case}"
    );
    if case == 2 {
        return;
    }
    let (_, pixels) = g.metal.textures.rgba(dst).unwrap();
    for px in pixels.chunks_exact(4) {
        for (&a, b) in px.iter().zip([95u8, 5, 7, 255]) {
            assert!(a.abs_diff(b) <= 1, "wrong diffuse graph pixel {px:?}");
        }
    }
}

#[test]
#[ignore = "requires a real Vulkan hardware adapter with D32FloatStencil8"]
fn actual_ordered_gpu_batch_packed_depth_and_cpu_error_boundary() {
    // All buffers/textures below are self-authored fixtures. The two commands
    // use exactly the production MTL draw decoder and ordered execution path.
    use crate::metal::gpu_batch::{self, ClearPass};
    use wineglass_graphics::metal_batch::BatchContext;
    let (context, adapter) =
        BatchContext::hardware_fixture().expect("real Vulkan hardware required");
    let mut g = FrameworkState::new();
    let mut mem = GuestMemory::new();
    let dev = g.objc.alloc_object("MTLDevice");
    g.metal.device = Some(dev);
    let dst = g.objc.alloc_object("MTLTexture");
    let ds = g.objc.alloc_object("MTLTexture");
    let shad = g.objc.alloc_object("MTLTexture");
    g.metal.textures.drawable(dst, 64, 64, 80);
    g.metal.textures.drawable(ds, 64, 64, 260);
    g.metal.textures.drawable(shad, 2, 2, 252);
    let region = mem.allocate_scratch(64).unwrap();
    let data = mem.allocate_scratch(32768).unwrap();
    let reg = |mem: &mut GuestMemory, w: u64, h: u64| {
        for (i, v) in [0, 0, 0, w, h, 1].into_iter().enumerate() {
            mem.write_u64(region + 8 * i as u64, v).unwrap();
        }
    };
    reg(&mut mem, 64, 64);
    let seed = [0, 0, 0, 0, 3, 33, 44, 55].repeat(64 * 64);
    mem.write_bytes(data, &seed).unwrap();
    call(
        &mut g,
        &mut mem,
        ds,
        "replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
        &[region, 0, data, 512],
    );
    reg(&mut mem, 2, 2);
    let raw_depth: Vec<_> = [0.1f32, 0.9, 0.3, 1.]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    mem.write_bytes(data, &raw_depth).unwrap();
    call(
        &mut g,
        &mut mem,
        shad,
        "replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
        &[region, 0, data, 8],
    );
    let td = g.objc.alloc_object("MTLTextureDescriptor");
    call(&mut g, &mut mem, td, "setTextureType:", &[5]);
    let cube = call(&mut g, &mut mem, dev, "newTextureWithDescriptor:", &[td]);
    assert_ne!(cube, 0);
    reg(&mut mem, 1, 1);
    for face in 0..6u64 {
        mem.write_bytes(data, &[13 + face as u8 * 3, 29, 101, 255])
            .unwrap();
        call(
            &mut g,
            &mut mem,
            cube,
            "replaceRegion:mipmapLevel:slice:withBytes:bytesPerRow:bytesPerImage:",
            &[region, 0, face, data, 4, 4],
        );
    }
    let p = UiPass {
        color: dst,
        depth: ds,
        stencil: ds,
        clear_depth: Some(0.),
        clear_stencil: Some(9),
    };
    let clear = ClearPass {
        pass: p,
        color: [0; 4],
    };
    let id: [f32; 16] = [
        1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
    ];
    fn put(dst: &mut [u8], at: usize, vals: &[f32]) {
        for (i, x) in vals.iter().enumerate() {
            dst[at + i * 4..at + i * 4 + 4].copy_from_slice(&x.to_le_bytes());
        }
    }
    let bind = |v: Vec<u8>| Input::Bytes(Arc::from(v.into_boxed_slice()));
    let make = |z: f32, tint: [f32; 4]| {
        let mut v = HashMap::new();
        let mut f = HashMap::new();
        let mut vp = vec![0; 64];
        put(&mut vp, 0, &id);
        v.insert(0, bind(vp));
        let mut draw = vec![0; 540];
        put(&mut draw, 0, &id);
        put(&mut draw, 64, &id);
        put(&mut draw, 432, &[0., 0., 0., 0.025]);
        put(&mut draw, 448, &[0., 0., 0., 0.05]);
        put(&mut draw, 464, &[0., 0., 0., 0.01]);
        v.insert(1, bind(draw.clone()));
        let mut sm = vec![0; 64];
        let mut shadow_matrix = id;
        shadow_matrix[0] = 0.5;
        shadow_matrix[5] = 0.5;
        shadow_matrix[12] = 0.5;
        shadow_matrix[13] = 0.5;
        put(&mut sm, 0, &shadow_matrix);
        v.insert(2, bind(sm));
        let mut globals = vec![0; 124];
        put(&mut globals, 0, &[0., 0., 1., 0.]);
        put(&mut globals, 16, &[0.8, 0.7, 0.5, 1.]);
        put(&mut globals, 76, &[1.]);
        put(&mut globals, 120, &[1.]);
        f.insert(0, bind(globals));
        draw.resize(256, 0);
        put(&mut draw, 180, &[0., 0.75]);
        put(&mut draw, 240, &[1., 1., 0., 0.]);
        f.insert(2, bind(draw));
        let mut shadow = vec![0; 448];
        put(&mut shadow, 432, &[0.8, 0., 0., 0.15]);
        f.insert(3, bind(shadow));
        let mut mat = vec![0; 16];
        put(&mut mat, 0, &tint);
        f.insert(4, bind(mat));
        let mut verts = Vec::new();
        for (x, y) in [
            (-1f32, -1f32),
            (1., -1.),
            (-1., 1.),
            (-1., 1.),
            (1., -1.),
            (1., 1.),
        ] {
            let mut slot = vec![0; 44];
            put(
                &mut slot,
                0,
                &[x, y, z, 0.1 * x, 0.05 * y, 1., 1., 0., 0., 1.],
            );
            slot[40..44].copy_from_slice(&[153, 178, 204, 255]);
            verts.extend(slot);
        }
        v.insert(8, bind(verts));
        let attrs = [(30, 0), (30, 12), (31, 24), (9, 40)]
            .into_iter()
            .map(|(format, offset)| Attribute {
                slot: 8,
                offset,
                format,
                step: 1,
                rate: 1,
                stride: 44,
            })
            .collect();
        let shader = geo::FragmentOp::WorldColor {
            cookies: false,
            instance: None,
            shadow: true,
            color_mode: geo::GraphColorMode::Color,
        };
        let state = geo::Raster {
            depth_compare: 6,
            depth_write: true,
            ..Default::default()
        };
        Draw {
            pipeline: Pipeline {
                attrs,
                shader,
                merged_canvas: false,
                color: ColorState {
                    format: 80,
                    mask: 15,
                    blend: false,
                },
                blend: Default::default(),
                depth: 260,
                stencil: 260,
            },
            enc: Encoder {
                pass: Some(p),
                src: cube,
                src2: shad,
                v,
                f,
                state,
                ..Default::default()
            },
            sampler: geo::Sampler {
                min: 1,
                mag: 1,
                ..Default::default()
            },
            sampler2: None,
            sampler3: None,
            world_cookie_sampler: None,
            world_base_sampler: None,
            primitive: Primitive {
                mode: 3,
                count: 6,
                start: 0,
                indices: None,
                base: 0,
                instances: 1,
                base_instance: 0,
            },
        }
    };
    let near = make(0.75, [0.65, 0.8, 0.35, 1.]);
    let far = make(0.25, [1., 0.1, 0.2, 1.]);
    // Real distinct main cookie and additional-light atlas subresources.
    // The loaded run exercises the actual cookie/self-illum packet exporter
    // and binding path, not just the previously proven no-cookie shader.
    let main_cookie = g.objc.alloc_object("MTLTexture");
    let atlas = g.objc.alloc_object("MTLTexture");
    reg(&mut mem, 2, 2);
    for (tex, bytes) in [
        (
            main_cookie,
            [
                11, 99, 231, 255, 190, 20, 45, 210, 71, 206, 125, 70, 42, 80, 209, 255,
            ],
        ),
        (
            atlas,
            [
                149, 91, 36, 255, 100, 231, 73, 255, 220, 72, 194, 255, 19, 167, 240, 255,
            ],
        ),
    ] {
        g.metal.textures.drawable(tex, 2, 2, 70);
        mem.write_bytes(data, &bytes).unwrap();
        call(
            &mut g,
            &mut mem,
            tex,
            "replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
            &[region, 0, data, 8],
        );
    }
    let cookie_variant = |mut draw: Draw, tint: [f32; 4]| {
        draw.pipeline.shader = geo::FragmentOp::WorldColor {
            cookies: true,
            instance: None,
            shadow: true,
            color_mode: geo::GraphColorMode::SelfIllum,
        };
        draw.enc.src3 = main_cookie;
        draw.enc.src4 = atlas;
        draw.world_cookie_sampler = Some(geo::Sampler {
            min: 1,
            mag: 1,
            ..Default::default()
        });
        let mut globals = vec![0; 140];
        put(&mut globals, 16, &[0., 0., 1., 0.]);
        put(&mut globals, 32, &[0.8, 0.7, 0.5, 1.]);
        put(&mut globals, 48, &[1.]);
        put(&mut globals, 92, &[1.]);
        put(&mut globals, 136, &[1.]);
        draw.enc.f.insert(0, bind(globals));
        let mut lights = vec![0; 2048];
        put(&mut lights, 48, &[0.3, -0.2, 1.0, 0.]);
        put(&mut lights, 560, &[0.25, 0.15, 0.05, 1.]);
        put(&mut lights, 1072, &[0.1, 0., 0., 1.]);
        put(&mut lights, 1584, &[0., 0., 1., 0.]);
        draw.enc.f.insert(1, bind(lights));
        let mut material_draw = vec![0; 256];
        put(&mut material_draw, 180, &[1., 0.75]);
        put(&mut material_draw, 192, &[3.]);
        put(&mut material_draw, 240, &[1., 1., 0., 0.]);
        draw.enc.f.insert(2, bind(material_draw));
        let mut cookies = vec![0; 2768];
        put(&mut cookies, 0, &id);
        cookies[64..68].copy_from_slice(&8u32.to_le_bytes());
        put(&mut cookies, 80 + 64 * 3, &id);
        put(&mut cookies, 2128 + 16 * 3, &[1., 1., 0., 0.]);
        put(&mut cookies, 2640 + 4 * 3, &[1.]);
        draw.enc.f.insert(4, bind(cookies));
        let mut material = vec![0; 20];
        put(&mut material, 0, &tint);
        put(&mut material, 16, &[0.125]);
        draw.enc.f.insert(5, bind(material));
        draw
    };
    let loaded_near = cookie_variant(near.clone(), [0.65, 0.8, 0.35, 1.]);
    let loaded_far = cookie_variant(far.clone(), [1., 0.1, 0.2, 1.]);

    let result_addr = mem.allocate_scratch(16).unwrap();
    // Two GPU-eligible draws followed by a real CPU ordering boundary. A
    // later failing CPU operation must not undo their committed attachments,
    // and no subsequent Fill may execute.
    let ops = vec![
        Blit::BeginRender(17, Ok(clear)),
        Blit::ClearUiDepthStencil(p),
        Blit::Clear(dst, clear.color),
        Blit::GpuCanvas(17, near.clone()),
        Blit::GpuCanvas(17, far.clone()),
        Blit::EndRender(17),
        Blit::Fill(result_addr, 0x55, 8),
        Blit::Copy(0, result_addr + 8, 8),
        Blit::Fill(result_addr + 8, 0x66, 8),
    ];
    let initial = g.metal.textures.clone();
    // Interior-run fixture: nonuniform pre-existing color and D32 depth, and
    // real uniform stencil with distinct original padding. Left half starts
    // in front of every new draw and must survive the native Load unchanged.
    let mut loaded_color = Vec::new();
    let mut loaded_ds = Vec::new();
    for i in 0..64 * 64 {
        loaded_color.extend([((i * 13) % 251) as u8, 47, 83, 199]);
        let z = if i % 64 < 32 { 0.875f32 } else { 0.125 };
        loaded_ds.extend(z.to_le_bytes());
        loaded_ds.extend([9, (i % 239) as u8, 55, 96]);
    }
    reg(&mut mem, 64, 64);
    mem.write_bytes(data, &loaded_color).unwrap();
    call(
        &mut g,
        &mut mem,
        dst,
        "replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
        &[region, 0, data, 256],
    );
    mem.write_bytes(data, &loaded_ds).unwrap();
    call(
        &mut g,
        &mut mem,
        ds,
        "replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
        &[region, 0, data, 512],
    );
    let loaded_initial = g.metal.textures.clone();
    let mut loaded_ops = vec![
        Blit::BeginRender(19, Err("fixture-loaded-existing")),
        Blit::Fill(result_addr, 0x33, 8),
    ];
    for _ in 0..4 {
        loaded_ops.push(Blit::GpuCanvas(19, loaded_near.clone()));
        loaded_ops.push(Blit::GpuCanvas(19, loaded_far.clone()));
    }
    loaded_ops.extend([
        Blit::EndRender(19),
        Blit::Copy(0, result_addr + 8, 8),
        Blit::Fill(result_addr + 8, 0x66, 8),
    ]);
    let mut cpu_loaded = loaded_initial.clone();
    assert_eq!(
        gpu_batch::execute_work(
            0,
            loaded_ops.clone(),
            &mut cpu_loaded,
            &Default::default(),
            &mut mem
        ),
        Err("execute-buffer-copy")
    );
    // Mutate genuine sampled guest textures through their real API. These
    // are the same object ids and shapes, only new process-unique generations.
    // Atlas remains unchanged; compare old and new exact CPU output.
    let old_generations =
        [cube, shad, main_cookie, atlas].map(|id| g.metal.textures.generation(id));
    reg(&mut mem, 1, 1);
    for face in 0..6u64 {
        mem.write_bytes(data, &[219, 170, 15 + face as u8 * 3, 255])
            .unwrap();
        call(
            &mut g,
            &mut mem,
            cube,
            "replaceRegion:mipmapLevel:slice:withBytes:bytesPerRow:bytesPerImage:",
            &[region, 0, face, data, 4, 4],
        );
    }
    reg(&mut mem, 2, 2);
    let new_depth: Vec<_> = [0.95f32, 0.1, 0.8, 0.05]
        .into_iter()
        .flat_map(f32::to_le_bytes)
        .collect();
    mem.write_bytes(data, &new_depth).unwrap();
    call(
        &mut g,
        &mut mem,
        shad,
        "replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
        &[region, 0, data, 8],
    );
    mem.write_bytes(
        data,
        &[
            230, 15, 80, 255, 31, 240, 171, 90, 150, 100, 24, 230, 255, 51, 53, 255,
        ],
    )
    .unwrap();
    call(
        &mut g,
        &mut mem,
        main_cookie,
        "replaceRegion:mipmapLevel:withBytes:bytesPerRow:",
        &[region, 0, data, 8],
    );
    let new_generations =
        [cube, shad, main_cookie, atlas].map(|id| g.metal.textures.generation(id));
    for i in 0..3 {
        assert!(new_generations[i] > old_generations[i]);
    }
    assert_eq!(new_generations[3], old_generations[3]);
    let mutated_initial = g.metal.textures.clone();
    let mut mutated_ops = loaded_ops.clone();
    for (i, draw) in mutated_ops
        .iter_mut()
        .filter_map(|op| match op {
            Blit::GpuCanvas(_, d) => Some(d),
            _ => None,
        })
        .enumerate()
    {
        if i % 2 == 0 {
            draw.enc.state.scissor = Some([32, 0, 16, 64]);
        } else {
            // Different vertex and index ranges (four vertices, triangle
            // strip) plus distinct material and depth. Both draw packets
            // contribute actual output; a misbound slab cannot pass merely
            // because the second draw was depth-occluded.
            draw.enc.state.scissor = Some([48, 0, 16, 64]);
            let Input::Bytes(v) = draw.enc.v.get(&8).unwrap() else {
                panic!("fixture inline vertices")
            };
            let quad = [&v[..3 * 44], &v[5 * 44..6 * 44]].concat();
            draw.enc.v.insert(8, bind(quad));
            draw.primitive.mode = 4;
            draw.primitive.count = 4;
        }
    }
    let mut cpu_mutated = mutated_initial.clone();
    assert_eq!(
        gpu_batch::execute_work(
            0,
            mutated_ops.clone(),
            &mut cpu_mutated,
            &Default::default(),
            &mut mem
        ),
        Err("execute-buffer-copy")
    );
    assert_ne!(
        cpu_mutated.test_raw_plane(dst),
        cpu_loaded.test_raw_plane(dst)
    );
    let mut scalar = initial.clone();
    assert_eq!(
        gpu_batch::execute_work(0, ops.clone(), &mut scalar, &Default::default(), &mut mem),
        Err("execute-buffer-copy")
    );
    let old = scalar.rgba(dst).unwrap().1;
    let old_depth = scalar.test_raw_plane(ds).unwrap().to_vec();
    mem.write_bytes(result_addr, &[0; 16]).unwrap();
    let _scope = gpu_batch::install_hardware_fixture(context);
    let mut actual = initial;
    assert_eq!(
        gpu_batch::execute_work(0, ops, &mut actual, &Default::default(), &mut mem),
        Err("execute-buffer-copy")
    );
    assert_eq!(
        gpu_batch::fixture_successes(),
        1,
        "fixture must dispatch a real GPU island, not pass via scalar fallback"
    );
    let cold_stats = gpu_batch::fixture_stats().unwrap();
    assert_eq!((cold_stats.source_hits, cold_stats.source_uploads), (0, 2));
    let got = actual.rgba(dst).unwrap().1;
    assert!(old.iter().any(|&v| v != 0));
    assert_eq!(old.len(), got.len());
    let difference = old
        .iter()
        .zip(&got)
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap();
    assert!(difference <= 1, "GPU/CPU color difference {difference}");
    let d = actual.test_raw_plane(ds).unwrap();
    assert_eq!(d, old_depth);
    assert!(d.chunks_exact(8).all(
        |p| f32::from_le_bytes(p[..4].try_into().unwrap()) == 0.75 && p[4..] == [9, 33, 44, 55]
    ));
    assert_eq!(
        mem.read_bytes(result_addr, 16).unwrap(),
        [0x55; 8].into_iter().chain([0; 8]).collect::<Vec<_>>()
    );
    eprintln!("[metal gpu ordered fixture] adapter={adapter} real packed depth/stencil and readback+CPU error ordering, max_color_difference={difference}");
    // The same warmed hardware context now starts at an interior CPU
    // boundary with no clear marker. Verify actual restored color and varied
    // depth, unchanged left-half pixels, stencil and every padding byte.
    mem.write_bytes(result_addr, &[0; 16]).unwrap();
    let mut gpu_loaded = loaded_initial.clone();
    assert_eq!(
        gpu_batch::execute_work(
            0,
            loaded_ops.clone(),
            &mut gpu_loaded,
            &Default::default(),
            &mut mem
        ),
        Err("execute-buffer-copy")
    );
    assert_eq!(
        gpu_batch::fixture_successes(),
        2,
        "loaded island must use real GPU, not scalar"
    );
    let loaded_stats = gpu_batch::fixture_stats().unwrap();
    assert_eq!(
        (loaded_stats.source_hits, loaded_stats.source_uploads),
        (2, 2)
    );
    let cpu_color = cpu_loaded.test_raw_plane(dst).unwrap();
    let native_color = gpu_loaded.test_raw_plane(dst).unwrap();
    let cpu_depth = cpu_loaded.test_raw_plane(ds).unwrap();
    let native_depth = gpu_loaded.test_raw_plane(ds).unwrap();
    assert_eq!(cpu_depth, native_depth);
    let mut max_loaded = 0;
    for (i, (a, b)) in cpu_color
        .chunks_exact(4)
        .zip(native_color.chunks_exact(4))
        .enumerate()
    {
        if i % 64 < 32 {
            assert_eq!(a, b);
            assert_eq!(b, &loaded_color[i * 4..i * 4 + 4]);
            assert_eq!(
                &native_depth[i * 8..i * 8 + 8],
                &loaded_ds[i * 8..i * 8 + 8]
            );
        } else {
            for (&x, &y) in a.iter().zip(b) {
                max_loaded = max_loaded.max(x.abs_diff(y));
            }
            assert_eq!(
                f32::from_le_bytes(native_depth[i * 8..i * 8 + 4].try_into().unwrap()),
                0.75
            );
        }
    }
    assert!(
        max_loaded <= 1,
        "GPU/CPU loaded color difference {max_loaded}"
    );
    assert_eq!(
        mem.read_bytes(result_addr, 16).unwrap(),
        [0x33; 8].into_iter().chain([0; 8]).collect::<Vec<_>>()
    );
    eprintln!("[metal gpu loaded fixture] adapter={adapter} varying actual depth and color, unchanged loaded pixels/padding, eight draws, max_color_difference={max_loaded}");

    // Same device and exact original source generations: a warm repeat must
    // reuse all four immutable sampled resources, with exact native bytes.
    let mut repeat = loaded_initial;
    mem.write_bytes(result_addr, &[0; 16]).unwrap();
    assert_eq!(
        gpu_batch::execute_work(
            0,
            loaded_ops.clone(),
            &mut repeat,
            &Default::default(),
            &mut mem
        ),
        Err("execute-buffer-copy")
    );
    assert_eq!(gpu_batch::fixture_successes(), 3);
    let warm_stats = gpu_batch::fixture_stats().unwrap();
    assert_eq!(
        (
            warm_stats.source_hits,
            warm_stats.source_uploads,
            warm_stats.source_upload_bytes
        ),
        (4, 0, 0)
    );
    assert_eq!(repeat.test_raw_plane(dst), gpu_loaded.test_raw_plane(dst));
    assert_eq!(repeat.test_raw_plane(ds), gpu_loaded.test_raw_plane(ds));

    // Subsequent same-id writes must not reuse old GPU mirrors. Only the
    // unchanged actual atlas may hit. Preserve the CPU error ordering too.
    let mut mutated = mutated_initial.clone();
    mem.write_bytes(result_addr, &[0; 16]).unwrap();
    assert_eq!(
        gpu_batch::execute_work(
            0,
            mutated_ops.clone(),
            &mut mutated,
            &Default::default(),
            &mut mem
        ),
        Err("execute-buffer-copy")
    );
    assert_eq!(gpu_batch::fixture_successes(), 4);
    let changed_stats = gpu_batch::fixture_stats().unwrap();
    assert_eq!(
        (changed_stats.source_hits, changed_stats.source_uploads),
        (1, 3)
    );
    assert_eq!(mutated.test_raw_plane(ds), cpu_mutated.test_raw_plane(ds));
    for (i, p) in mutated
        .test_raw_plane(ds)
        .unwrap()
        .chunks_exact(8)
        .enumerate()
    {
        let want = if i % 64 < 32 {
            0.875
        } else if i % 64 < 48 {
            0.75
        } else {
            0.25
        };
        assert_eq!(f32::from_le_bytes(p[..4].try_into().unwrap()), want);
    }
    let changed_color = mutated.test_raw_plane(dst).unwrap();
    assert_ne!(changed_color, gpu_loaded.test_raw_plane(dst).unwrap());
    assert!(changed_color
        .iter()
        .zip(cpu_mutated.test_raw_plane(dst).unwrap())
        .all(|(a, b)| a.abs_diff(*b) <= 1));
    assert_eq!(
        mem.read_bytes(result_addr, 16).unwrap(),
        [0x33; 8].into_iter().chain([0; 8]).collect::<Vec<_>>()
    );
    eprintln!("[metal gpu residency fixture] 4 warm source hits, 0 uploads, changed source hits/uploads=1/3; warm source_ms={:.3} prepare_ms={:.3} render_readback_ms={:.3}, every native repeat byte matched",warm_stats.source_ms,warm_stats.prepare_ms,warm_stats.render_readback_ms);

    // Compare the actual 206-draw setup scale observed in a live world,
    // using synthetic geometry and the same warmed GPU, source resources and
    // pipeline. Old method: 3 buffers per packet. New: exactly 3 per island.
    let pair: Vec<_> = mutated_ops
        .iter()
        .filter(|op| matches!(op, Blit::GpuCanvas(..)))
        .take(2)
        .cloned()
        .collect();
    let mut large = vec![mutated_ops[0].clone(), mutated_ops[1].clone()];
    for _ in 0..103 {
        large.extend(pair.iter().cloned());
    }
    large.extend(mutated_ops[mutated_ops.len() - 3..].iter().cloned());
    let mut times = [Vec::<f64>::new(), Vec::<f64>::new()];
    let native_color = mutated.test_raw_plane(dst).unwrap();
    let native_depth = mutated.test_raw_plane(ds).unwrap();
    let prior = gpu_batch::fixture_successes();
    for sample in 0..6 {
        let single = sample % 2 == 0;
        gpu_batch::fixture_force_single_draw_buffers(single).unwrap();
        let mut frame = mutated_initial.clone();
        mem.write_bytes(result_addr, &[0; 16]).unwrap();
        assert_eq!(
            gpu_batch::execute_work(0, large.clone(), &mut frame, &Default::default(), &mut mem),
            Err("execute-buffer-copy")
        );
        assert_eq!(gpu_batch::fixture_successes(), prior + sample as u64 + 1);
        assert_eq!(frame.test_raw_plane(dst).unwrap(), native_color);
        assert_eq!(frame.test_raw_plane(ds).unwrap(), native_depth);
        let stats = gpu_batch::fixture_stats().unwrap();
        assert_eq!((stats.source_hits, stats.source_uploads), (4, 0));
        times[usize::from(!single)].push(stats.prepare_ms);
    }
    gpu_batch::fixture_force_single_draw_buffers(false).unwrap();
    for sample in &mut times {
        sample.sort_by(f64::total_cmp);
    }
    eprintln!("[metal gpu packed A/B] 206 real draw packets on {adapter}, same device/warm sources and exact native pixels: per-packet prepare median {:.3}ms, packed prepare median {:.3}ms",times[0][1],times[1][1]);
}

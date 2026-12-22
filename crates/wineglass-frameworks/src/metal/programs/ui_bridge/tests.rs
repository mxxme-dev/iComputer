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
fn canvas_bridge_obeys_descriptor_offsets_inline_snapshots_and_late_index_writes() {
    sampled_indexed_fixture(false, false, false);
}
#[test]
fn splash_bridge_uses_swapped_attributes_and_actual_vertex_uniform_layout() {
    sampled_indexed_fixture(true, false, false);
}
#[test]
fn graph_mesh_uses_two_attributes_and_no_fragment_resources() {
    sampled_indexed_fixture(false, true, false);
}
#[test]
fn graph_depth_only_pipeline_writes_depth16_without_color() {
    sampled_indexed_fixture(false, true, true);
}
fn sampled_indexed_fixture(splash: bool, mesh_draw: bool, depth_only: bool) {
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
    assert!(g.metal.textures.clear(dst, [0; 4]));
    // Shader compiler has separate reflection, specialization and source-matching tests.
    let v = obj(&mut g, "MTLFunction");
    let f = obj(&mut g, "MTLFunction");
    g.metal.programs.functions.insert(
        v,
        (
            "vert".into(),
            if mesh_draw {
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
            if mesh_draw {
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
    let attrs = if splash {
        [(30, 0), (29, 16), (9, 12)]
    } else {
        [(30, 0), (9, 12), (29, 16)]
    };
    for (i, (fmt, off)) in attrs
        .into_iter()
        .take(if mesh_draw { 2 } else { 3 })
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
    }
    let pso = msg!(dev, "newRenderPipelineStateWithDescriptor:error:", desc, 0);
    assert_ne!(pso, 0);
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
    let slots: &[(u64, u64)] = if mesh_draw {
        &[(0, 64), (1, 64)]
    } else if splash {
        &[(0, 64), (1, 752), (2, 16)]
    } else {
        &[(0, 56), (1, 112), (2, 64), (3, 336)]
    };
    for &(slot, len) in slots {
        m.write_bytes(base, &zero).unwrap();
        let ones: &[u64] = if mesh_draw {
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
        msg!(e, "setVertexBytes:length:atIndex:", base, len, slot);
    }
    m.write_bytes(base, &zero).unwrap();
    if splash {
        m.write_u32(base, 1.25f32.to_bits()).unwrap();
    }
    if !mesh_draw {
        msg!(
            e,
            "setFragmentBytes:length:atIndex:",
            base,
            if splash { 8 } else { 16 },
            0
        );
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
        m.write_u32(
            addr + 12,
            if mesh_draw {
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
        assert_eq!(m.read_bytes(base + 64, 32).unwrap(), [0, 128].repeat(16));
        return;
    }
    for pixel in pixels.chunks_exact(4) {
        for (c, w) in pixel.iter().zip([41u8, 113, 179, 255]) {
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
    assert!(fetch(attr, 0, &streams, &buffers, &m).is_none());
    streams.insert(7, Input::Bytes(Arc::from([0u8, 0, 255, 128, 64, 255])));
    assert_eq!(
        fetch(attr, 0, &streams, &buffers, &m).unwrap(),
        [1., 128. / 255., 64. / 255., 1.]
    );
    assert!(fetch(attr, 1, &streams, &buffers, &m).is_none());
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
            color: ColorState {
                format: 70,
                ..Default::default()
            },
            blend: Default::default(),
            depth: 0,
            stencil: 0,
        },
        sampler: Default::default(),
        primitive: Primitive {
            mode: 3,
            start: 0,
            count: 3,
            indices: None,
            base: 0,
        },
    };
    let mem = GuestMemory::new();
    let buffers = HashMap::new();
    draw.enc.v.insert(0, floats(&[0.; 40]));
    assert!(!draw.execute(&mut store, &buffers, &mem));
    draw.enc.v.insert(0, floats(&[0.; 41]));
    assert!(draw.execute(&mut store, &buffers, &mem));
    assert_eq!(&store.rgba(2).unwrap().1[..], &[189, 0, 64, 255].repeat(4));
}

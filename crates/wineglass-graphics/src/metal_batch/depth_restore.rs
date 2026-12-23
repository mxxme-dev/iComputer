//! Restore actual CPU-owned depth into a fresh native render attachment.
//! WebGPU forbids buffer-to-depth copies; use a color staging texture and
//! write the original IEEE f32 values through a full-screen depth pass.
use super::{BatchLoad, BatchTarget};
pub(super) struct Restore {
    layout: wgpu::BindGroupLayout,
    pipeline: wgpu::RenderPipeline,
}
impl Restore {
    pub(super) fn new(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Metal restore-depth staging layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("native Metal destination depth restore"),
            source: wgpu::ShaderSource::Wgsl(
                r#"
@group(0) @binding(0) var original: texture_2d<f32>;
@vertex fn position(@builtin(vertex_index) corner:u32)->@builtin(position) vec4<f32>{
    let x = f32((corner & 1u) * 4u) - 1.0;
    let y = f32((corner >> 1u) * 4u) - 1.0;
    return vec4<f32>(x,y,0.0,1.0);
}
@fragment fn original_depth(@builtin(position) center:vec4<f32>)->@builtin(frag_depth) f32{
    return textureLoad(original,vec2<i32>(center.xy),0).r;
}
"#
                .into(),
            ),
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Metal full-screen exact D32 restore"),
            layout: Some(&pipeline_layout),
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Always,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: "position",
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: "original_depth",
                compilation_options: Default::default(),
                targets: &[],
            }),
        });
        Self { layout, pipeline }
    }
    pub(super) fn record(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: BatchTarget,
        depth_view: &wgpu::TextureView,
        load: BatchLoad<'_>,
    ) -> Option<()> {
        let [w, h] = target.size;
        let extent = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        let pixels = usize::try_from(u64::from(w) * u64::from(h)).ok()?;
        let dbpp = if target.depth == 260 { 8 } else { 4 };
        if load.depth.len() != pixels.checked_mul(dbpp)? {
            return None;
        }
        let mut packed = Vec::new();
        let data = if dbpp == 8 {
            let stencil = target.clear_stencil?;
            packed.try_reserve_exact(pixels.checked_mul(4)?).ok()?;
            for p in load.depth.chunks_exact(8) {
                if p[4] != stencil {
                    return None;
                }
                packed.extend_from_slice(&p[..4]);
            }
            packed.as_slice()
        } else {
            load.depth
        };
        if data
            .chunks_exact(4)
            .any(|p| !(0.0..=1.0).contains(&f32::from_le_bytes(p.try_into().unwrap())))
        {
            return None;
        }
        let staging = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("actual CPU depth values"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::ImageCopyTexture {
                texture: &staging,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            extent,
        );
        let view = staging.create_view(&Default::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            }],
        });
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("restore CPU depth before native draws"),
            color_attachments: &[],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: depth_view,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(0.),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: target.clear_stencil.map(|v| wgpu::Operations {
                    load: wgpu::LoadOp::Clear(u32::from(v)),
                    store: wgpu::StoreOp::Store,
                }),
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &bind, &[]);
        pass.draw(0..3, 0..1);
        Some(())
    }
}

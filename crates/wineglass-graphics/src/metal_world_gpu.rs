//! Isolated clean-room proof of the exact modeled unshadowed, uncookied
//! VertexColor+Color forward fragment. Not used by live Metal dispatch.
//! Inputs are already evaluated clip/world vertices and bounded material data.
//! The fixed-function test uses a real D32Float depth attachment (no stencil).
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug)]
pub struct WorldVertex {
    pub position: [f32; 4],
    pub color: [f32; 4],
    pub world: [f32; 3],
    pub normal: [f32; 3],
    pub sh: [f32; 3],
    pub shadow: [f32; 3],
}
#[derive(Clone, Copy, Debug, Default)]
pub struct WorldCookieProjection {
    pub matrix: [[f32; 4]; 4],
    pub rect: [f32; 4],
    pub kind: i32,
}
#[derive(Clone, Copy, Debug)]
pub struct WorldCookies {
    pub main: Option<[[f32; 4]; 4]>,
    pub main_format: f32,
    pub atlas_format: f32,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct WorldLight {
    pub position: [f32; 4],
    pub color: [f32; 3],
    pub attenuation: [f32; 4],
    pub spot: [f32; 3],
    pub cookie: Option<WorldCookieProjection>,
}
#[derive(Clone, Debug)]
pub struct WorldMaterial {
    pub main_direction: [f32; 3],
    pub main_color: [f32; 3],
    pub main_attenuation: f32,
    pub camera: [f32; 3],
    pub orthographic: bool,
    pub view: [f32; 3],
    pub hdr: [f32; 4],
    pub tint: [f32; 3],
    pub shadow: Option<[f32; 4]>,
    pub emission: Option<f32>,
    pub lerp_tint: Option<f32>,
    pub emission_tint: Option<[f32; 3]>,
    pub cookies: Option<WorldCookies>,
    pub lights: Vec<WorldLight>,
}
#[derive(Clone, Copy, Debug)]
pub struct CubeLevel<'a> {
    pub edge: u32,
    /// Metal and Vulkan both use +X,-X,+Y,-Y,+Z,-Z.
    pub faces: [&'a [u8]; 6],
}
#[derive(Clone, Copy, Debug)]
pub struct Cube<'a> {
    pub rgba8_srgb: bool,
    pub levels: &'a [CubeLevel<'a>],
    pub min_linear: bool,
    pub mag_linear: bool,
    pub mip_linear: bool,
}
#[derive(Clone, Copy, Debug)]
pub struct Target {
    pub size: [u32; 2],
    pub bgra: bool,
    pub blend_src_alpha: bool,
    pub clear_color: [f64; 4],
    pub clear_depth: f32,
}
#[derive(Debug)]
pub struct ProofOutput {
    pub rgba: Vec<u8>,
    pub native_color: Vec<u8>,
    pub depth: Vec<f32>,
    pub stencil: Option<Vec<u8>>,
    pub adapter: String,
    /// Separate submission and completion/readback timings.
    pub prepare_ms: f64,
    pub submit_ms: f64,
    pub wait_ms: f64,
    pub readback_ms: f64,
}
const MAX_DRAW_REPETITIONS: u32 = 1024;
const MAX_VERTICES: usize = 32768;
const MAX_PIXELS: u64 = 4 * 1024 * 1024;
const MAX_PROBE_BYTES: usize = 32 * 1024 * 1024;
const SHADER: &str = r#"
struct Material {
    main_dir:vec4<f32>, main_color:vec4<f32>, camera:vec4<f32>,
    view_dir:vec4<f32>, hdr:vec4<f32>, tint_count:vec4<f32>, shadow_params:vec4<f32>,
    mode:vec4<f32>, emission_tint:vec4<f32>, main_cookie_matrix:array<vec4<f32>,4>, cookie_info:vec4<f32>,
    lights:array<vec4<f32>,80>,
};
@group(0) @binding(0) var<uniform> m: Material;
@group(0) @binding(1) var probe: texture_cube<f32>;
@group(0) @binding(2) var probe_sampler: sampler;
@group(0) @binding(3) var shadow_map: texture_depth_2d;
@group(0) @binding(4) var shadow_sampler: sampler_comparison;
@group(0) @binding(5) var main_cookie: texture_2d<f32>;
@group(0) @binding(6) var main_cookie_sampler: sampler;
@group(0) @binding(7) var atlas_cookie: texture_2d<f32>;
@group(0) @binding(8) var atlas_cookie_sampler: sampler;
struct V {
    @builtin(position) pos:vec4<f32>,
    @location(0) color:vec4<f32>,
    @location(1) world:vec3<f32>,
    @location(2) normal:vec3<f32>,
    @location(3) sh:vec3<f32>,
    @location(4) shadow:vec3<f32>,
};
@vertex fn vs(@location(0) p:vec4<f32>, @location(1) c:vec4<f32>,
              @location(2) w:vec3<f32>, @location(3) n:vec3<f32>, @location(4) sh:vec3<f32>, @location(5) sc:vec3<f32>)->V {
    return V(p,c,w,n,sh,sc);
}
// Round exactly at the modeled half operation boundaries without requiring
// the optional native shader-f16 feature.
fn h(x:f32)->f32 {return unpack2x16float(pack2x16float(vec2<f32>(x,0.0))).x;}
fn h3(x:vec3<f32>)->vec3<f32> {return vec3<f32>(h(x.x),h(x.y),h(x.z));}
fn h4(x:vec4<f32>)->vec4<f32> {return vec4<f32>(h(x.x),h(x.y),h(x.z),h(x.w));}
fn unit(x:vec3<f32>)->vec3<f32>{return x*inverseSqrt(max(dot(x,x),1.17549435e-38));}
fn spec_lobe(dir:vec3<f32>, half_dir:vec3<f32>,n:vec3<f32>)->f32{
    let vh=clamp(dot(dir,half_dir),0.0,1.0);
    if m.mode.x!=0.0 {
        let nh=clamp(dot(n,half_dir),0.0,1.0);
        let denom=fma(nh*nh,-0.9375,1.00001001);
        return h(0.0625/((denom*denom)*max(h(vh*vh),0.100000001)*3.0)-6.10351562e-05);
    }
    return h(1.0/(max(h(vh*vh),0.100000001)*6.00012016)-6.10351562e-05);
}
fn rgb_brdf(diffuse:vec3<f32>,sp:f32)->vec3<f32>{
    return h3(fma(vec3<f32>(sp),vec3<f32>(h(0.0399999991)),diffuse));
}
fn shade(v:V, shadow_atten:f32, ck_main:vec3<f32>, ck_atlas:array<vec3<f32>,8>)->vec4<f32>{
    let n=unit(v.normal);
    var view=h3(m.view_dir.xyz);
    if m.camera.w==0.0 {view=h3(unit(m.camera.xyz-v.world));}
    var raw_diffuse=v.color.xyz*m.tint_count.xyz;
    if m.mode.x==1.0{raw_diffuse=v.color.xyz;}
    if m.mode.x==2.0{raw_diffuse=fma(vec3<f32>(m.mode.y),m.tint_count.xyz-v.color.xyz,v.color.xyz);}
    let diffuse=h3(raw_diffuse*vec3<f32>(0.959999979));
    let refl_dot=h(dot(-view,n));
    let twice=h(refl_dot+refl_dot);
    let refl=h3(fma(n,vec3<f32>(-twice),-view));
    let f0=h(1.0-clamp(h(dot(n,view)),0.0,1.0));
    let f1=h(f0*f0);
    let fres=h(f1*f1);
    let cube=h4(textureSampleLevel(probe,probe_sampler,refl,select(6.0,4.05000019,m.mode.x!=0.0)));
    let hdr_a=max(h(fma(h(m.hdr.w),h(cube.w-1.0),1.0)),0.0);
    let hdr=h(h(exp2(h(h(log2(hdr_a))*h(m.hdr.y))))*h(m.hdr.x));
    var reflect=h(fma(fres,2.23517418e-08,0.0399999991))*0.5;
    if m.mode.x!=0.0 {reflect=h(fma(fres,h(0.5),h(0.0399999991)))*0.941176474;}
    let ambient=h3(fma(v.sh,diffuse,h3(reflect*h3(cube.xyz*hdr))));
    let attenuation=(shadow_atten*m.main_dir.w)*clamp(h(dot(n,m.main_dir.xyz)),0.0,1.0);
    let direct=rgb_brdf(diffuse,spec_lobe(m.main_dir.xyz,unit(view+m.main_dir.xyz),n));
    var main_color=m.main_color.xyz;
    if m.cookie_info.x!=0.0{main_color=h3(ck_main*h3(main_color));}
    let base=h3(fma(direct,attenuation*main_color,ambient));
    var extra=vec3<f32>(0.0);
    var atlas_colors=ck_atlas;
    for(var i=0u;i<u32(m.tint_count.w);i++){
        let at=10u*i;
        let pos=m.lights[at];
        var light_color=m.lights[at+1u].xyz;
        if m.cookie_info.x!=0.0{light_color=h3(atlas_colors[i]*h3(light_color));}
        let atten=m.lights[at+2u];
        let spot_dir=m.lights[at+3u].xyz;
        let raw=fma(-v.world,vec3<f32>(pos.w),pos.xyz);
        let d2=max(dot(raw,raw),6.10351562e-05);
        let inv=inverseSqrt(d2);
        let dir=raw*inv;
        let d=d2*atten.x;
        let falloff=max(h(fma(-d,d,1.0)),0.0);
        let spot=clamp(h(fma(h(dot(spot_dir,dir)),h(atten.z),h(atten.w))),0.0,1.0);
        let a=(h(falloff*falloff)/d2)*h(spot*spot);
        let nd=a*clamp(h(dot(n,dir)),0.0,1.0);
        let b=rgb_brdf(diffuse,spec_lobe(dir,unit(fma(raw,vec3<f32>(inv),view)),n));
        extra=h3(fma(b,nd*light_color,extra));
    }
    var value=h3(extra+base);
    if m.mode.x==1.0{value=h3(fma(v.color.xyz*m.tint_count.xyz,vec3<f32>(m.mode.y),value));}
    if m.mode.x==3.0{value=h3(fma(v.color.xyz,m.emission_tint.xyz,value));}
    return vec4<f32>(min(value,vec3<f32>(65504.0)),1.0);
}
fn shadow_factor(v:V)->f32{
    let p=m.shadow_params;
    if p.x==0.0 || v.shadow.z<=0.0 || v.shadow.z>=1.0 {return 1.0;}
    let d=v.world-m.camera.xyz;
    let fade=clamp(fma(dot(d,d),p.z,p.w),0.0,1.0);
    if fade==1.0 && p.x>=0.0 && p.x<=1.0 {return 1.0;}
    let raw=h(textureSampleCompareLevel(shadow_map,shadow_sampler,v.shadow.xy,clamp(v.shadow.z,0.0,1.0)));
    let atten=h(fma(raw,p.x,h(1.0-p.x)));
    return h(fma(fade,h(1.0-atten),atten));
}
fn channel(raw:vec4<f32>,fmt:f32)->vec3<f32>{
    let c=h4(raw);
    if fmt==0.0{return c.xyz;}
    if fmt==1.0{return vec3<f32>(c.w);}
    return vec3<f32>(c.x);
}
fn project(a:vec4<f32>,b:vec4<f32>,c:vec4<f32>,d:vec4<f32>,world:vec3<f32>)->vec4<f32>{
    return fma(c,vec4<f32>(world.z),fma(a,vec4<f32>(world.x),world.y*b))+d;
}
fn main_sample(v:V)->vec3<f32>{
    let p=project(m.main_cookie_matrix[0],m.main_cookie_matrix[1],m.main_cookie_matrix[2],m.main_cookie_matrix[3],v.world);
    let uv=fma(p.xy,vec2<f32>(0.5),vec2<f32>(0.5));
    return channel(textureSampleLevel(main_cookie,main_cookie_sampler,uv,0.0),m.cookie_info.y);
}
fn atlas_uv(p:vec4<f32>,rect:vec4<f32>,kind:i32)->vec2<f32>{
    var uv=vec2<f32>(0.0);
    if kind==0{uv=clamp(fma(p.xy/p.w,vec2<f32>(0.5),vec2<f32>(0.5)),vec2<f32>(0.0),vec2<f32>(1.0));}
    else if kind==1{uv=fract(fma(p.xy,vec2<f32>(0.5),vec2<f32>(0.5)));}
    else{
        let n=normalize(p.xyz/p.w);
        let inv=1.0/max(abs(n.x)+abs(n.y)+abs(n.z),0.000001);
        let fold=clamp(-n.z*inv,0.0,1.0);
        let offset=select(vec2<f32>(-fold),vec2<f32>(fold),n.xy*inv>=vec2<f32>(0.0));
        uv=clamp(fma(fma(n.xy,vec2<f32>(inv),offset),vec2<f32>(0.5),vec2<f32>(0.5)),vec2<f32>(0.0),vec2<f32>(1.0));
    }
    return fma(rect.xy,uv,rect.zw);
}
fn empty_atlas()->array<vec3<f32>,8>{
    var colors:array<vec3<f32>,8>;
    for(var i=0u;i<8u;i++){colors[i]=vec3<f32>(1.0);}
    return colors;
}
fn atlas_samples(v:V)->array<vec3<f32>,8>{
    var colors=empty_atlas();
    for(var i=0u;i<u32(m.tint_count.w);i++){
        let at=10u*i;
        if m.lights[at+9u].x!=0.0{
            let p=project(m.lights[at+4u],m.lights[at+5u],m.lights[at+6u],m.lights[at+7u],v.world);
            let uv=atlas_uv(p,m.lights[at+8u],i32(m.lights[at+9u].y));
            colors[i]=channel(textureSampleLevel(atlas_cookie,atlas_cookie_sampler,uv,0.0),m.cookie_info.z);
        }
    }
    return colors;
}
@fragment fn fs(v:V)->@location(0) vec4<f32>{return shade(v,1.0,vec3<f32>(1.0),empty_atlas());}
@fragment fn fs_shadow(v:V)->@location(0) vec4<f32>{return shade(v,shadow_factor(v),vec3<f32>(1.0),empty_atlas());}
@fragment fn fs_main(v:V)->@location(0) vec4<f32>{return shade(v,1.0,main_sample(v),empty_atlas());}
@fragment fn fs_shadow_main(v:V)->@location(0) vec4<f32>{return shade(v,shadow_factor(v),main_sample(v),empty_atlas());}
@fragment fn fs_atlas(v:V)->@location(0) vec4<f32>{return shade(v,1.0,vec3<f32>(1.0),atlas_samples(v));}
@fragment fn fs_shadow_atlas(v:V)->@location(0) vec4<f32>{return shade(v,shadow_factor(v),vec3<f32>(1.0),atlas_samples(v));}
@fragment fn fs_both(v:V)->@location(0) vec4<f32>{return shade(v,1.0,main_sample(v),atlas_samples(v));}
@fragment fn fs_shadow_both(v:V)->@location(0) vec4<f32>{return shade(v,shadow_factor(v),main_sample(v),atlas_samples(v));}
"#;
const ATTR: [wgpu::VertexAttribute; 6] = wgpu::vertex_attr_array![0=>Float32x4,1=>Float32x4,2=>Float32x3,3=>Float32x3,4=>Float32x3,5=>Float32x3];

fn bytes(v: impl IntoIterator<Item = f32>) -> Vec<u8> {
    v.into_iter().flat_map(f32::to_le_bytes).collect()
}
fn v4(v: [f32; 3], w: f32) -> [f32; 4] {
    [v[0], v[1], v[2], w]
}
fn material_bytes(m: &WorldMaterial) -> Option<Vec<u8>> {
    if m.lights.len() > 8 {
        return None;
    }
    let mut lanes = vec![
        v4(m.main_direction, m.main_attenuation),
        v4(m.main_color, 0.),
        v4(m.camera, u32::from(m.orthographic) as f32),
        v4(m.view, 0.),
        m.hdr,
        v4(m.tint, m.lights.len() as f32),
        m.shadow.unwrap_or([0.; 4]),
    ];
    let mode = if m.emission.is_some() {
        1.
    } else if m.lerp_tint.is_some() {
        2.
    } else if m.emission_tint.is_some() {
        3.
    } else {
        0.
    };
    if u32::from(m.emission.is_some())
        + u32::from(m.lerp_tint.is_some())
        + u32::from(m.emission_tint.is_some())
        > 1
    {
        return None;
    }
    lanes.push([mode, m.emission.or(m.lerp_tint).unwrap_or(0.), 0., 0.]);
    lanes.push(v4(m.emission_tint.unwrap_or([0.; 3]), 0.));
    lanes.extend(m.cookies.and_then(|c| c.main).unwrap_or([[0.; 4]; 4]));
    lanes.push(
        m.cookies
            .map_or([0.; 4], |c| [1., c.main_format, c.atlas_format, 0.]),
    );
    for l in &m.lights {
        lanes.extend([l.position, v4(l.color, 0.), l.attenuation, v4(l.spot, 0.)]);
        if let Some(c) = l.cookie {
            lanes.extend(c.matrix);
            lanes.push(c.rect);
            lanes.push([1., c.kind as f32, 0., 0.]);
        } else {
            lanes.extend([[0.; 4]; 6]);
        }
    }
    lanes.resize(94, [0.; 4]);
    if lanes.iter().flatten().any(|x| !x.is_finite()) {
        return None;
    }
    Some(bytes(lanes.into_iter().flatten()))
}
fn validate_cube(c: Cube) -> Option<()> {
    let edge = c.levels.first()?.edge;
    if edge == 0 || edge > 2048 || c.levels.len() > edge.ilog2() as usize + 1 {
        return None;
    }
    let mut total = 0usize;
    for (i, l) in c.levels.iter().enumerate() {
        if l.edge != (edge >> i).max(1) {
            return None;
        }
        let n = (l.edge as usize)
            .checked_mul(l.edge as usize)?
            .checked_mul(4)?;
        if l.faces.iter().any(|f| f.len() != n) {
            return None;
        }
        total = total.checked_add(n.checked_mul(6)?)?;
    }
    (total <= MAX_PROBE_BYTES).then_some(())
}
/// Metal state represented by the proven world packet. The caller must pass the
/// exact attachment descriptor and target size, not merely a compatible format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorldPipelineKey {
    pub color: u64,
    pub shadow: bool,    // real comparison texture required by the shader
    pub cookie_mask: u8, // actual main/atlas sampled bindings: bits 1/2
    pub depth: u64,      // 0, D32Float, or optional real D32FloatStencil8
    pub depth_compare: u64,
    pub depth_write: bool,
    pub winding: u64,            // MTLWinding: 0 clockwise, 1 counter-clockwise.
    pub cull: u64,               // MTLCullMode: 0 none, 1 front, 2 back.
    pub write_mask: u8,          // Metal's R/G/B/A bits are 8/4/2/1.
    pub blend: Option<[u64; 6]>, // srcRGB,dstRGB,rgbOp,srcAlpha,dstAlpha,alphaOp
}
#[derive(Clone, Copy, Debug)]
pub struct WorldRaster {
    pub key: WorldPipelineKey,
    pub size: [u32; 2],
    pub viewport: [f32; 6],
    pub scissor: [u32; 4],
    pub blend_constant: [f32; 4],
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorldCubeSampler {
    pub min: u64,
    pub mag: u64,
    pub mip: u64,
    pub lod_min_bits: u32,
    pub lod_max_bits: u32,
    pub levels: u32,
}
#[derive(Clone, Copy, Debug)]
pub struct WorldCookieTexture {
    pub format: u64,
    pub size: [u32; 2],
    pub min: u64,
    pub mag: u64,
    pub s: u64,
    pub t: u64,
}
impl WorldCookieTexture {
    pub fn valid(self) -> bool {
        matches!(self.format, 70 | 71 | 80 | 81)
            && !self.size.contains(&0)
            && u64::from(self.size[0]) * u64::from(self.size[1]) <= MAX_PIXELS
            && self.min <= 1
            && self.mag == self.min
            && self.s <= 3
            && self.t <= 3
    }
    fn sampler(self, device: &wgpu::Device) -> Option<wgpu::Sampler> {
        if !self.valid() {
            return None;
        }
        let address = |n| match n {
            0 | 1 => wgpu::AddressMode::ClampToEdge,
            2 => wgpu::AddressMode::Repeat,
            _ => wgpu::AddressMode::MirrorRepeat,
        };
        let filter = if self.min == 1 {
            wgpu::FilterMode::Linear
        } else {
            wgpu::FilterMode::Nearest
        };
        Some(device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: address(self.s),
            address_mode_v: address(self.t),
            min_filter: filter,
            mag_filter: filter,
            lod_min_clamp: 0.,
            lod_max_clamp: 0.,
            ..Default::default()
        }))
    }
}
#[derive(Clone, Debug)]
pub struct WorldColorPacket {
    pub vertices: Vec<WorldVertex>,
    pub indices: Vec<u32>,
    pub material: WorldMaterial,
    pub raster: WorldRaster,
    pub sampler: WorldCubeSampler,
    pub cube_format: u64,
    pub shadow_format: Option<u64>,
    pub main_cookie: Option<WorldCookieTexture>,
    pub atlas_cookie: Option<WorldCookieTexture>,
}
fn format_color(n: u64, features: wgpu::Features) -> Option<wgpu::TextureFormat> {
    use wgpu::TextureFormat as F;
    Some(match n {
        70 => F::Rgba8Unorm,
        71 => F::Rgba8UnormSrgb,
        80 => F::Bgra8Unorm,
        81 => F::Bgra8UnormSrgb,
        92 if features.contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE) => F::Rg11b10Float,
        _ => return None,
    })
}
fn format_depth(n: u64, features: wgpu::Features) -> Option<Option<wgpu::TextureFormat>> {
    use wgpu::TextureFormat as F;
    Some(match n {
        0 => None,
        252 => Some(F::Depth32Float),
        260 if features.contains(wgpu::Features::DEPTH32FLOAT_STENCIL8) => {
            Some(F::Depth32FloatStencil8)
        }
        _ => return None,
    })
}
fn sampled_depth_format(n: u64, features: wgpu::Features) -> Option<wgpu::TextureFormat> {
    if n == 250 {
        Some(wgpu::TextureFormat::Depth16Unorm)
    } else {
        format_depth(n, features).flatten()
    }
}
fn compare(n: u64) -> Option<wgpu::CompareFunction> {
    use wgpu::CompareFunction as F;
    Some(match n {
        0 => F::Never,
        1 => F::Less,
        2 => F::Equal,
        3 => F::LessEqual,
        4 => F::Greater,
        5 => F::NotEqual,
        6 => F::GreaterEqual,
        7 => F::Always,
        _ => return None,
    })
}
fn factor(n: u64, alpha: bool) -> Option<wgpu::BlendFactor> {
    use wgpu::BlendFactor as F;
    Some(match n {
        0 => F::Zero,
        1 => F::One,
        2 => F::Src,
        3 => F::OneMinusSrc,
        4 => F::SrcAlpha,
        5 => F::OneMinusSrcAlpha,
        6 => F::Dst,
        7 => F::OneMinusDst,
        8 => F::DstAlpha,
        9 => F::OneMinusDstAlpha,
        10 if !alpha => F::SrcAlphaSaturated,
        10 => F::One,
        11 => F::Constant,
        12 => F::OneMinusConstant,
        // Color/alpha share WebGPU's vector constant; alpha-replicate only
        // maps directly for the alpha component. Other cases rejected.
        13 if alpha => F::Constant,
        14 if alpha => F::OneMinusConstant,
        _ => return None,
    })
}
fn blend_component(src: u64, dst: u64, op: u64, alpha: bool) -> Option<wgpu::BlendComponent> {
    use wgpu::BlendOperation as O;
    let operation = match op {
        0 => O::Add,
        1 => O::Subtract,
        2 => O::ReverseSubtract,
        3 => O::Min,
        4 => O::Max,
        _ => return None,
    };
    // Min/Max ignore guest factors; WebGPU requires both One for these ops.
    let (src_factor, dst_factor) = if op >= 3 {
        (wgpu::BlendFactor::One, wgpu::BlendFactor::One)
    } else {
        (factor(src, alpha)?, factor(dst, alpha)?)
    };
    Some(wgpu::BlendComponent {
        src_factor,
        dst_factor,
        operation,
    })
}
impl WorldRaster {
    pub fn valid(self) -> bool {
        let [w, h] = self.size;
        let [x, y, vw, vh, z0, z1] = self.viewport;
        let [sx, sy, sw, sh] = self.scissor;
        w!=0&&h!=0&&u64::from(w)*u64::from(h)<=MAX_PIXELS&&
        self.viewport.iter().all(|v|v.is_finite())&&x>=0.&&y>=0.&&vw>0.&&vh>0.&&
        x+vw<=w as f32&&y+vh<=h as f32&&z0>=0.&&z0<=z1&&z1<=1.&&
        sw>0&&sh>0&&sx.checked_add(sw).is_some_and(|v|v<=w)&&sy.checked_add(sh).is_some_and(|v|v<=h)&&
        self.key.write_mask<=15&&self.key.depth_compare<8&&self.key.winding<=1&&self.key.cull<=2&&
        (self.key.depth!=0||(!self.key.depth_write&&self.key.depth_compare==7))&&
        self.blend_constant.iter().all(|v|(0. ..=1.).contains(v))&&
        self.key.blend.is_none_or(|b|blend_component(b[0],b[1],b[2],false).is_some()&&blend_component(b[3],b[4],b[5],true).is_some())&&
        // Packed unsigned HDR alpha/blend behavior needs separate oracle tests.
        (self.key.color!=92||self.key.blend.is_none())
    }
}
impl WorldCubeSampler {
    pub fn valid(self) -> bool {
        let (lo, hi) = (
            f32::from_bits(self.lod_min_bits),
            f32::from_bits(self.lod_max_bits),
        );
        self.min <= 1
            && self.mag <= 1
            && self.mip <= 2
            && self.levels > 0
            && self.levels <= 15
            && lo.is_finite()
            && hi.is_finite()
            && lo >= 0.
            && lo <= hi
    }
    fn create(self, device: &wgpu::Device) -> Option<wgpu::Sampler> {
        if !self.valid() {
            return None;
        }
        let filter = |b| {
            if b == 1 {
                wgpu::FilterMode::Linear
            } else {
                wgpu::FilterMode::Nearest
            }
        };
        let max = (self.levels - 1) as f32;
        let (lo, hi) = if self.mip == 0 {
            (0., 0.)
        } else {
            (
                f32::from_bits(self.lod_min_bits).min(max),
                f32::from_bits(self.lod_max_bits).min(max),
            )
        };
        Some(device.create_sampler(&wgpu::SamplerDescriptor {
            min_filter: filter(self.min),
            mag_filter: filter(self.mag),
            mipmap_filter: filter(u64::from(self.mip == 2)),
            lod_min_clamp: lo,
            lod_max_clamp: hi,
            ..Default::default()
        }))
    }
}
impl WorldColorPacket {
    pub fn valid(&self) -> bool {
        let shadow_dead = match self.material.shadow {
            None => true,
            Some(p) => {
                p[0] == 0.
                    || ((0. ..=1.).contains(&p[0]) && p[2] >= 0. && p[3] >= 1.)
                    || (self
                        .vertices
                        .iter()
                        .all(|v| v.position[3] > 0. && v.shadow[2].is_finite())
                        && (self.vertices.iter().all(|v| v.shadow[2] == 0.)
                            || self.vertices.iter().all(|v| v.shadow[2] <= -1e-4)
                            || self.vertices.iter().all(|v| v.shadow[2] >= 1.0001)))
            }
        };
        let main_required = self.material.cookies.is_some_and(|c| c.main.is_some());
        let atlas_required = self.material.lights.iter().any(|l| l.cookie.is_some());
        let cookie_bits = u8::from(main_required) | 2 * u8::from(atlas_required);
        (self.raster.key.cookie_mask == cookie_bits
            && main_required == self.main_cookie.is_some()
            && atlas_required == self.atlas_cookie.is_some()
            && (!atlas_required || self.material.cookies.is_some())
            && self.main_cookie.is_none_or(|t| t.valid())
            && self
                .atlas_cookie
                .is_none_or(|t| t.valid() && t.min == 1 && t.s == 0 && t.t == 0))
            && (if self.raster.key.shadow {
                self.material.shadow.is_some()
                    && self
                        .shadow_format
                        .is_some_and(|f| matches!(f, 250 | 252 | 260))
            } else {
                shadow_dead && self.shadow_format.is_none()
            })
            && self.raster.valid()
            && self.sampler.valid()
            && matches!(self.cube_format, 70 | 71 | 80 | 81)
            && !self.vertices.is_empty()
            && self.vertices.len() <= MAX_VERTICES
            && !self.indices.is_empty()
            && self.indices.len() % 3 == 0
            && self.indices.len() <= MAX_VERTICES * 3
            && self
                .indices
                .iter()
                .all(|&i| (i as usize) < self.vertices.len())
            && material_bytes(&self.material).is_some()
            && self.vertices.iter().all(|v| {
                v.position
                    .iter()
                    .chain(v.color.iter())
                    .chain(v.world.iter())
                    .chain(v.normal.iter())
                    .chain(v.sh.iter())
                    .chain(v.shadow.iter())
                    .all(|f| f.is_finite())
            })
    }
}
/// Pipeline and samplers are bounded caches tied to exactly one Vulkan device.
/// A prepared draw owns every temporary buffer/bind group and borrows no
/// framework memory; retain all prepared draws until the pass has ended.
pub struct WorldColorPipeline {
    device: std::sync::Arc<wgpu::Device>,
    module: wgpu::ShaderModule,
    pipelines: std::collections::HashMap<WorldPipelineKey, std::sync::Arc<wgpu::RenderPipeline>>,
    samplers: std::collections::HashMap<WorldCubeSampler, wgpu::Sampler>,
    shadow_sampler: wgpu::Sampler,
}
pub struct PreparedWorldColor {
    pipeline: std::sync::Arc<wgpu::RenderPipeline>,
    bindings: wgpu::BindGroup,
    _material: std::sync::Arc<wgpu::Buffer>,
    vertices: std::sync::Arc<wgpu::Buffer>,
    indices: std::sync::Arc<wgpu::Buffer>,
    vertex_range: std::ops::Range<u64>,
    index_range: std::ops::Range<u64>,
    count: u32,
    raster: WorldRaster,
}
#[derive(Clone)]
struct PackedRange {
    uniform: std::ops::Range<u64>,
    vertex: std::ops::Range<u64>,
    index: std::ops::Range<u64>,
}
/// The exact packets and their nonoverlapping, aligned native buffer ranges.
/// Borrowing the validated packets prevents a caller from accidentally binding
/// geometry or uniforms from a different draw. Only three native buffers are
/// allocated per island rather than three per draw.
pub(crate) struct PackedWorldDraws<'a> {
    packets: Vec<&'a WorldColorPacket>,
    material: std::sync::Arc<wgpu::Buffer>,
    vertices: std::sync::Arc<wgpu::Buffer>,
    indices: std::sync::Arc<wgpu::Buffer>,
    ranges: Vec<PackedRange>,
}
impl WorldColorPipeline {
    pub fn new(device: std::sync::Arc<wgpu::Device>) -> Option<Self> {
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("exact WorldColor no-shadow/no-cookie"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        if let Some(e) = pollster::block_on(device.pop_error_scope()) {
            eprintln!("[metal gpu world] module: {e:?}");
            return None;
        }
        let shadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            min_filter: wgpu::FilterMode::Linear,
            mag_filter: wgpu::FilterMode::Linear,
            compare: Some(wgpu::CompareFunction::GreaterEqual),
            lod_min_clamp: 0.,
            lod_max_clamp: 0.,
            ..Default::default()
        });
        Some(Self {
            device,
            module,
            pipelines: Default::default(),
            samplers: Default::default(),
            shadow_sampler,
        })
    }
    pub fn supports(&self, packet: &WorldColorPacket) -> bool {
        packet.valid()
            && format_color(packet.raster.key.color, self.device.features()).is_some()
            && format_depth(packet.raster.key.depth, self.device.features()).is_some()
            && packet
                .shadow_format
                .is_none_or(|f| sampled_depth_format(f, self.device.features()).is_some())
    }
    fn get_pipeline(
        &mut self,
        key: WorldPipelineKey,
    ) -> Option<std::sync::Arc<wgpu::RenderPipeline>> {
        if let Some(p) = self.pipelines.get(&key) {
            return Some(p.clone());
        }
        if self.pipelines.len() >= 64 {
            return None;
        }
        let fmt = format_color(key.color, self.device.features())?;
        let depth_fmt = format_depth(key.depth, self.device.features())?;
        let blend = if let Some(b) = key.blend {
            Some(wgpu::BlendState {
                color: blend_component(b[0], b[1], b[2], false)?,
                alpha: blend_component(b[3], b[4], b[5], true)?,
            })
        } else {
            None
        };
        let mut mask = wgpu::ColorWrites::empty();
        for (i, c) in [
            wgpu::ColorWrites::RED,
            wgpu::ColorWrites::GREEN,
            wgpu::ColorWrites::BLUE,
            wgpu::ColorWrites::ALPHA,
        ]
        .into_iter()
        .enumerate()
        {
            if key.write_mask & (8 >> i) != 0 {
                mask |= c;
            }
        }
        let ds = if let Some(format) = depth_fmt {
            Some(wgpu::DepthStencilState {
                format,
                depth_write_enabled: key.depth_write,
                depth_compare: compare(key.depth_compare)?,
                // The exporter rejects active stencil and nonzero depth bias.
                stencil: Default::default(),
                bias: Default::default(),
            })
        } else {
            None
        };
        // Both Metal and WebGPU classify orientation in framebuffer
        // coordinates (Y down), not the clip-space sign. Clockwise is Metal's
        // default and the software rasterizer's positive screen-area case.
        let front_face = match key.winding {
            0 => wgpu::FrontFace::Cw,
            1 => wgpu::FrontFace::Ccw,
            _ => return None,
        };
        let cull_mode = match key.cull {
            0 => None,
            1 => Some(wgpu::Face::Front),
            2 => Some(wgpu::Face::Back),
            _ => return None,
        };
        self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let p = self
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("cached exact WorldColor"),
                layout: None,
                primitive: wgpu::PrimitiveState {
                    front_face,
                    cull_mode,
                    ..Default::default()
                },
                depth_stencil: ds,
                multisample: Default::default(),
                multiview: None,
                vertex: wgpu::VertexState {
                    module: &self.module,
                    entry_point: "vs",
                    compilation_options: Default::default(),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: 80,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &ATTR,
                    }],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &self.module,
                    entry_point: match (key.shadow, key.cookie_mask) {
                        (false, 0) => "fs",
                        (true, 0) => "fs_shadow",
                        (false, 1) => "fs_main",
                        (true, 1) => "fs_shadow_main",
                        (false, 2) => "fs_atlas",
                        (true, 2) => "fs_shadow_atlas",
                        (false, 3) => "fs_both",
                        (true, 3) => "fs_shadow_both",
                        _ => return None,
                    },
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: fmt,
                        blend,
                        write_mask: mask,
                    })],
                }),
            });
        if let Some(e) = pollster::block_on(self.device.pop_error_scope()) {
            eprintln!("[metal gpu world] pipeline: {e:?}");
            return None;
        }
        let p = std::sync::Arc::new(p);
        self.pipelines.insert(key, p.clone());
        Some(p)
    }
    /// Pack fresh evaluated vertex/index/material bytes in native buffer
    /// slabs. Offsets refer to exactly one draw; uniform alignment is queried
    /// from this actual WebGPU device. No guest address or unverified hash is
    /// retained across writes/frames.
    pub(crate) fn pack_draws<'a>(
        &self,
        packets: impl IntoIterator<Item = &'a WorldColorPacket>,
    ) -> Option<PackedWorldDraws<'a>> {
        let limits = self.device.limits();
        let uniform_align =
            usize::try_from(limits.min_uniform_buffer_offset_alignment.max(1)).ok()?;
        let mut material = Vec::new();
        let mut vertices = Vec::new();
        let mut indices = Vec::new();
        let mut refs = Vec::new();
        let mut ranges = Vec::new();
        for packet in packets {
            if refs.len() >= 256 || !self.supports(packet) {
                return None;
            }
            let uniform = material_bytes(&packet.material)?;
            if uniform.len() > limits.max_uniform_buffer_binding_size as usize {
                return None;
            }
            let u = material.len().checked_add(uniform_align - 1)? / uniform_align * uniform_align;
            let v = vertices.len();
            let ix = indices.len();
            let end_u = u.checked_add(uniform.len())?;
            let end_v = v.checked_add(packet.vertices.len().checked_mul(80)?)?;
            let end_ix = ix.checked_add(packet.indices.len().checked_mul(4)?)?;
            if end_u.checked_add(end_v)?.checked_add(end_ix)? > MAX_PROBE_BYTES
                || [end_u, end_v, end_ix]
                    .iter()
                    .any(|&v| v as u64 > limits.max_buffer_size)
            {
                return None;
            }
            material.resize(u, 0);
            material.extend_from_slice(&uniform);
            vertices.extend(packet.vertices.iter().flat_map(|v| {
                v.position
                    .into_iter()
                    .chain(v.color)
                    .chain(v.world)
                    .chain(v.normal)
                    .chain(v.sh)
                    .chain(v.shadow)
                    .flat_map(f32::to_le_bytes)
            }));
            indices.extend(packet.indices.iter().flat_map(|i| i.to_le_bytes()));
            if vertices.len() != end_v || indices.len() != end_ix {
                return None;
            }
            refs.push(packet);
            ranges.push(PackedRange {
                uniform: u as u64..end_u as u64,
                vertex: v as u64..end_v as u64,
                index: ix as u64..end_ix as u64,
            });
        }
        if refs.is_empty() {
            return None;
        }
        self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        use wgpu::util::DeviceExt;
        let buf = |data: &[u8], usage| {
            std::sync::Arc::new(
                self.device
                    .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                        label: Some("fresh packed Metal draw data"),
                        contents: data,
                        usage,
                    }),
            )
        };
        let material = buf(&material, wgpu::BufferUsages::UNIFORM);
        let vertices = buf(&vertices, wgpu::BufferUsages::VERTEX);
        let indices = buf(&indices, wgpu::BufferUsages::INDEX);
        if pollster::block_on(self.device.pop_error_scope()).is_some() {
            return None;
        }
        Some(PackedWorldDraws {
            packets: refs,
            material,
            vertices,
            indices,
            ranges,
        })
    }
    /// Resident cube must be created by caller from exactly the declared guest
    /// texture format, levels and six faces, on the same device. No readback
    /// or submission takes place here; only draw buffers and bindings.
    pub fn prepare(
        &mut self,
        packet: &WorldColorPacket,
        cube: &wgpu::Texture,
        shadow: Option<&wgpu::Texture>,
    ) -> Option<PreparedWorldColor> {
        self.prepare_with_cookies(packet, cube, shadow, None, None)
    }
    pub fn prepare_with_cookies(
        &mut self,
        packet: &WorldColorPacket,
        cube: &wgpu::Texture,
        shadow: Option<&wgpu::Texture>,
        main_cookie: Option<&wgpu::Texture>,
        atlas_cookie: Option<&wgpu::Texture>,
    ) -> Option<PreparedWorldColor> {
        let packed = self.pack_draws([packet])?;
        self.prepare_packed_with_cookies(&packed, 0, cube, shadow, main_cookie, atlas_cookie)
    }
    pub(crate) fn prepare_packed_with_cookies(
        &mut self,
        packed: &PackedWorldDraws<'_>,
        draw_index: usize,
        cube: &wgpu::Texture,
        shadow: Option<&wgpu::Texture>,
        main_cookie: Option<&wgpu::Texture>,
        atlas_cookie: Option<&wgpu::Texture>,
    ) -> Option<PreparedWorldColor> {
        let packet = *packed.packets.get(draw_index)?;
        let range = packed.ranges.get(draw_index)?;
        if cube.dimension() != wgpu::TextureDimension::D2
            || cube.depth_or_array_layers() != 6
            || cube.width() != cube.height()
            || cube.sample_count() != 1
            || cube.mip_level_count() != packet.sampler.levels
            || cube.format() != format_color(packet.cube_format, self.device.features())?
            || !cube.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING)
        {
            return None;
        }
        let shadow_view = match (packet.shadow_format, shadow) {
            (None, None) => None,
            (Some(f), Some(tex))
                if tex.dimension() == wgpu::TextureDimension::D2
                    && tex.depth_or_array_layers() == 1
                    && tex.sample_count() == 1
                    && tex.format() == sampled_depth_format(f, self.device.features())?
                    && tex.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING) =>
            {
                Some(tex.create_view(&wgpu::TextureViewDescriptor {
                    aspect: wgpu::TextureAspect::DepthOnly,
                    base_mip_level: 0,
                    mip_level_count: Some(1),
                    ..Default::default()
                }))
            }
            _ => return None,
        };
        let cookie_view = |spec: Option<WorldCookieTexture>,
                           tex: Option<&wgpu::Texture>|
         -> Option<Option<(wgpu::TextureView, wgpu::Sampler)>> {
            match (spec, tex) {
                (None, None) => Some(None),
                (Some(s), Some(t))
                    if s.valid()
                        && t.dimension() == wgpu::TextureDimension::D2
                        && t.depth_or_array_layers() == 1
                        && t.sample_count() == 1
                        && t.width() == s.size[0]
                        && t.height() == s.size[1]
                        && t.format() == format_color(s.format, self.device.features())?
                        && t.usage().contains(wgpu::TextureUsages::TEXTURE_BINDING) =>
                {
                    Some(Some((
                        t.create_view(&wgpu::TextureViewDescriptor {
                            base_mip_level: 0,
                            mip_level_count: Some(1),
                            ..Default::default()
                        }),
                        s.sampler(&self.device)?,
                    )))
                }
                _ => None,
            }
        };
        let main_view = cookie_view(packet.main_cookie, main_cookie)?;
        let atlas_view = cookie_view(packet.atlas_cookie, atlas_cookie)?;
        let pipeline = self.get_pipeline(packet.raster.key)?;
        if !self.samplers.contains_key(&packet.sampler) {
            if self.samplers.len() >= 64 {
                return None;
            }
            self.samplers
                .insert(packet.sampler, packet.sampler.create(&self.device)?);
        }
        let uniform_size = std::num::NonZeroU64::new(range.uniform.end - range.uniform.start)?;
        let sampler = self.samplers.get(&packet.sampler)?;
        self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let view = cube.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::Cube),
            ..Default::default()
        });
        let mut entries = vec![
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &packed.material,
                    offset: range.uniform.start,
                    size: Some(uniform_size),
                }),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ];
        if let Some(ref sv) = shadow_view {
            entries.push(wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::TextureView(sv),
            });
            entries.push(wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::Sampler(&self.shadow_sampler),
            });
        }
        if let Some((ref v, ref sampler)) = main_view {
            entries.push(wgpu::BindGroupEntry {
                binding: 5,
                resource: wgpu::BindingResource::TextureView(v),
            });
            entries.push(wgpu::BindGroupEntry {
                binding: 6,
                resource: wgpu::BindingResource::Sampler(sampler),
            });
        }
        if let Some((ref v, ref sampler)) = atlas_view {
            entries.push(wgpu::BindGroupEntry {
                binding: 7,
                resource: wgpu::BindingResource::TextureView(v),
            });
            entries.push(wgpu::BindGroupEntry {
                binding: 8,
                resource: wgpu::BindingResource::Sampler(sampler),
            });
        }
        let bindings = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &pipeline.get_bind_group_layout(0),
            entries: &entries,
        });
        if let Some(e) = pollster::block_on(self.device.pop_error_scope()) {
            eprintln!("[metal gpu world] draw resources: {e:?}");
            return None;
        }
        Some(PreparedWorldColor {
            pipeline,
            bindings,
            _material: packed.material.clone(),
            vertices: packed.vertices.clone(),
            indices: packed.indices.clone(),
            vertex_range: range.vertex.clone(),
            index_range: range.index.clone(),
            count: packet.indices.len() as u32,
            raster: packet.raster,
        })
    }
}
impl PreparedWorldColor {
    /// Caller supplies a pass with matching formats/size, load/store actions,
    /// and validated ordered resident attachments. No framebuffer is fabricated.
    pub fn record<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        let [x, y, w, h, z0, z1] = self.raster.viewport;
        let [sx, sy, sw, sh] = self.raster.scissor;
        let c = self.raster.blend_constant;
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bindings, &[]);
        pass.set_viewport(x, y, w, h, z0, z1);
        pass.set_scissor_rect(sx, sy, sw, sh);
        if self.raster.key.blend.is_some() {
            pass.set_blend_constant(wgpu::Color {
                r: c[0] as f64,
                g: c[1] as f64,
                b: c[2] as f64,
                a: c[3] as f64,
            });
        }
        pass.set_vertex_buffer(0, self.vertices.slice(self.vertex_range.clone()));
        pass.set_index_buffer(
            self.indices.slice(self.index_range.clone()),
            wgpu::IndexFormat::Uint32,
        );
        pass.draw_indexed(0..self.count, 0, 0..1);
    }
}

/// Hardware adapter only. No live state is ever substituted. If device or
/// validation fails callers get None, rather than a synthesized frame.
pub fn run_proof(
    vertices: &[WorldVertex],
    indices: &[u32],
    material: &WorldMaterial,
    cube: Cube,
    target: Target,
    repetitions: u32,
) -> Option<ProofOutput> {
    let packet = WorldColorPacket {
        vertices: vertices.to_vec(),
        indices: indices.to_vec(),
        material: material.clone(),
        raster: WorldRaster {
            key: WorldPipelineKey {
                color: if target.bgra { 80 } else { 70 },
                shadow: false,
                cookie_mask: 0,
                depth: 252,
                depth_compare: 6,
                depth_write: true,
                winding: 0,
                cull: 0,
                write_mask: 15,
                blend: target.blend_src_alpha.then_some([4, 5, 0, 1, 5, 0]),
            },
            size: target.size,
            viewport: [0., 0., target.size[0] as f32, target.size[1] as f32, 0., 1.],
            scissor: [0, 0, target.size[0], target.size[1]],
            blend_constant: [0.; 4],
        },
        sampler: WorldCubeSampler {
            min: u64::from(cube.min_linear),
            mag: u64::from(cube.mag_linear),
            mip: if cube.mip_linear { 2 } else { 1 },
            lod_min_bits: 0f32.to_bits(),
            lod_max_bits: f32::MAX.to_bits(),
            levels: cube.levels.len() as u32,
        },
        cube_format: if cube.rgba8_srgb { 71 } else { 70 },
        shadow_format: None,
        main_cookie: None,
        atlas_cookie: None,
    };
    run_packet_proof(&packet, cube, None, target, repetitions)
}
#[derive(Clone, Copy, Debug)]
pub struct ProofShadow<'a> {
    pub size: [u32; 2],
    pub format: u64,
    pub bytes: &'a [u8],
}
/// Identity of a real immutable CPU snapshot. The caller must change
/// generation whenever its allocation/content changes. It may discard this
/// sample-only cache at each batch boundary; no framebuffer alias is implied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ShadowDepthKey {
    pub texture_id: u64,
    pub generation: u64,
    pub format: u64, // D32Float or D32FloatStencil8 only
    pub size: [u32; 2],
}
struct DepthUploadKernel {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
}
impl DepthUploadKernel {
    fn new(device: &wgpu::Device, target_format: wgpu::TextureFormat) -> Option<Self> {
        device.push_error_scope(wgpu::ErrorFilter::Validation);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("actual native shadow depth upload"),
            source: wgpu::ShaderSource::Wgsl(
                r#"
@group(0) @binding(0) var source:texture_2d<f32>;
@vertex fn vs(@builtin(vertex_index) i:u32)->@builtin(position) vec4<f32>{
 var p=vec2<f32>(-1.0,-1.0);
 if i==1u{p=vec2<f32>(3.0,-1.0);}if i==2u{p=vec2<f32>(-1.0,3.0);}
 return vec4<f32>(p,0.0,1.0);
}
@fragment fn fs(@builtin(position) p:vec4<f32>)->@builtin(frag_depth) f32 {
 return textureLoad(source,vec2<i32>(p.xy),0).x;
}
"#
                .into(),
            ),
        });
        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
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
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[&bind_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("cached shadow depth upload"),
            layout: Some(&layout),
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: target_format,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Always,
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            multiview: None,
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: "vs",
                compilation_options: Default::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: "fs",
                compilation_options: Default::default(),
                targets: &[],
            }),
        });
        if let Some(e) = pollster::block_on(device.pop_error_scope()) {
            eprintln!("[metal gpu shadow upload] pipeline: {e:?}");
            return None;
        }
        Some(Self {
            pipeline,
            layout: bind_layout,
        })
    }
}
/// Decode precisely the depth aspect of a validated native D32 source. Packed
/// D32S8 input preserves its original CPU stencil and padding by not writing
/// the CPU memory at all; the resulting GPU mirror is *only* for depth sampling.
fn decode_shadow_depth(key: ShadowDepthKey, bytes: &[u8]) -> Option<Vec<u8>> {
    if key.texture_id == 0
        || key.size.contains(&0)
        || u64::from(key.size[0]) * u64::from(key.size[1]) > MAX_PIXELS
    {
        return None;
    }
    let texel = match key.format {
        252 => 4,
        260 => 8,
        _ => return None,
    };
    let n = (key.size[0] as usize).checked_mul(key.size[1] as usize)?;
    if bytes.len() != n.checked_mul(texel)? {
        return None;
    }
    let mut out = Vec::with_capacity(n.checked_mul(4)?);
    for b in bytes.chunks_exact(texel) {
        let v = f32::from_le_bytes(b[..4].try_into().ok()?);
        if !(0. ..=1.).contains(&v) {
            return None;
        }
        out.extend_from_slice(&b[..4]);
    }
    Some(out)
}
/// The exact native texture returned by this cache is a read-only shadow-view
/// resource, never an authoritative render attachment or a stencil mirror.
/// It is produced by a real frag_depth render on the same queue since WebGPU
/// does not permit buffer writes to D32 depth. Cache entries are bounded and
/// keyed by real allocation/content generation; an old Arc remains valid for
/// already prepared draws until its owner drops it.
pub struct ShadowDepthUploadCache {
    device: std::sync::Arc<wgpu::Device>,
    queue: std::sync::Arc<wgpu::Queue>,
    kernels: std::collections::HashMap<u64, DepthUploadKernel>,
    entries: std::collections::HashMap<ShadowDepthKey, std::sync::Arc<wgpu::Texture>>,
}
impl ShadowDepthUploadCache {
    pub fn new(device: std::sync::Arc<wgpu::Device>, queue: std::sync::Arc<wgpu::Queue>) -> Self {
        Self {
            device,
            queue,
            kernels: Default::default(),
            entries: Default::default(),
        }
    }
    pub fn clear_batch(&mut self) {
        self.entries.clear();
    }
    pub fn get(&self, key: ShadowDepthKey) -> Option<std::sync::Arc<wgpu::Texture>> {
        self.entries.get(&key).cloned()
    }
    pub fn get_or_upload(
        &mut self,
        key: ShadowDepthKey,
        bytes: &[u8],
    ) -> Option<std::sync::Arc<wgpu::Texture>> {
        if let Some(v) = self.get(key) {
            return Some(v);
        }
        let decoded = decode_shadow_depth(key, bytes)?;
        let fmt = format_depth(key.format, self.device.features())??;
        if key
            .size
            .iter()
            .any(|&v| v > self.device.limits().max_texture_dimension_2d)
        {
            return None;
        }
        // Retiring a newer allocation generation never mutates an earlier
        // texture referenced by a previously prepared draw.
        self.entries.retain(|k, _| k.texture_id != key.texture_id);
        let bytes = |k: &ShadowDepthKey| {
            u64::from(k.size[0]) * u64::from(k.size[1]) * if k.format == 260 { 8 } else { 4 }
        };
        let mut used: u64 = self.entries.keys().map(bytes).sum();
        let required = bytes(&key);
        if required > 64 * 1024 * 1024 {
            return None;
        }
        // Retire old immutable mirrors when residency reaches its budget.
        // Previously prepared draws hold actual Arc references, so eviction
        // never changes the resource of an earlier draw.
        while self.entries.len() >= 16 || used + required > 64 * 1024 * 1024 {
            let oldest = self.entries.keys().min_by_key(|k| k.generation).copied()?;
            used -= bytes(&oldest);
            self.entries.remove(&oldest);
        }
        if !self.kernels.contains_key(&key.format) {
            self.kernels
                .insert(key.format, DepthUploadKernel::new(&self.device, fmt)?);
        }
        let kernel = self.kernels.get(&key.format)?;
        self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let size = wgpu::Extent3d {
            width: key.size[0],
            height: key.size[1],
            depth_or_array_layers: 1,
        };
        let create = |format, usage| {
            self.device.create_texture(&wgpu::TextureDescriptor {
                label: None,
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        let source = create(
            wgpu::TextureFormat::R32Float,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        );
        self.queue.write_texture(
            wgpu::ImageCopyTexture {
                texture: &source,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &decoded,
            wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some(4 * key.size[0]),
                rows_per_image: Some(key.size[1]),
            },
            size,
        );
        let dst = create(
            fmt,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
        );
        let sv = source.create_view(&Default::default());
        let dv = dst.create_view(&Default::default());
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &kernel.layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&sv),
            }],
        });
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("native shadow depth aspect only"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &dv,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&kernel.pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.draw(0..3, 0..1);
        }
        self.queue.submit([enc.finish()]);
        if let Some(e) = pollster::block_on(self.device.pop_error_scope()) {
            eprintln!("[metal gpu shadow upload] texture: {e:?}");
            return None;
        }
        let dst = std::sync::Arc::new(dst);
        self.entries.insert(key, dst.clone());
        Some(dst)
    }
}
#[cfg(test)]
mod shadow_upload_tests {
    use super::*;
    #[test]
    fn native_depth_decode_rejects_non_depth_and_invalid_fields() {
        let key = ShadowDepthKey {
            texture_id: 1,
            generation: 2,
            format: 252,
            size: [2, 1],
        };
        let v = bytes([0.25, 0.75]);
        assert_eq!(decode_shadow_depth(key, &v).unwrap(), v);
        assert!(decode_shadow_depth(ShadowDepthKey { format: 70, ..key }, &v).is_none());
        assert!(decode_shadow_depth(key, &bytes([0.5, f32::NAN])).is_none());
        assert!(decode_shadow_depth(key, &bytes([0.5, 1.2])).is_none());
        assert!(decode_shadow_depth(key, &v[..4]).is_none());
        let mut packed = Vec::new();
        for f in [0.25f32, 0.75] {
            packed.extend(f.to_le_bytes());
            packed.extend([9, 33, 44, 55]);
        }
        assert_eq!(
            decode_shadow_depth(ShadowDepthKey { format: 260, ..key }, &packed).unwrap(),
            v
        );
    }
}
/// Exercise the same prepared production packet/cache API, with opt-in readback
/// for correctness measurement. Packed depth/stencil uses the actual optional
/// feature and separately reads the unchanged stencil aspect.
pub fn run_packet_proof(
    packet: &WorldColorPacket,
    cube: Cube,
    shadow: Option<ProofShadow>,
    target: Target,
    repetitions: u32,
) -> Option<ProofOutput> {
    run_cookie_packet_proof(packet, cube, shadow, None, None, target, repetitions)
}
pub fn run_cookie_packet_proof(
    packet: &WorldColorPacket,
    cube: Cube,
    shadow: Option<ProofShadow>,
    main_cookie: Option<&[u8]>,
    atlas_cookie: Option<&[u8]>,
    target: Target,
    repetitions: u32,
) -> Option<ProofOutput> {
    run_loaded_cookie_packet_proof(
        packet,
        cube,
        shadow,
        main_cookie,
        atlas_cookie,
        None,
        target,
        repetitions,
    )
}
pub fn run_loaded_cookie_packet_proof(
    packet: &WorldColorPacket,
    cube: Cube,
    shadow: Option<ProofShadow>,
    main_cookie: Option<&[u8]>,
    atlas_cookie: Option<&[u8]>,
    initial_color: Option<&[u8]>,
    target: Target,
    repetitions: u32,
) -> Option<ProofOutput> {
    let started = Instant::now();
    if !packet.valid()
        || packet.raster.size != target.size
        || repetitions == 0
        || repetitions > MAX_DRAW_REPETITIONS
        || !matches!(packet.raster.key.color, 70 | 71 | 80 | 81 | 92)
        || !matches!(packet.raster.key.depth, 252 | 260)
        || !(0. ..=1.).contains(&target.clear_depth)
        || target.clear_color.iter().any(|x| !(0. ..=1.).contains(x))
        || packet.shadow_format != shadow.map(|s| s.format)
    {
        return None;
    }
    if let Some(raw) = initial_color {
        if raw.len() != target.size[0] as usize * target.size[1] as usize * 4 {
            return None;
        }
        if packet.raster.key.color == 92
            && raw.chunks_exact(4).any(|p| {
                let v = u32::from_le_bytes(p.try_into().unwrap());
                [(v >> 6) & 31, (v >> 17) & 31, (v >> 27) & 31].contains(&31)
            })
        {
            return None;
        }
    }
    validate_cube(cube)?;
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends: wgpu::Backends::VULKAN,
        ..Default::default()
    });
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        compatible_surface: None,
        force_fallback_adapter: false,
    }))?;
    let info = adapter.get_info();
    if info.backend != wgpu::Backend::Vulkan || info.device_type == wgpu::DeviceType::Cpu {
        return None;
    }
    let features = adapter.features()
        & (wgpu::Features::DEPTH32FLOAT_STENCIL8 | wgpu::Features::RG11B10UFLOAT_RENDERABLE);
    let (device, queue) = pollster::block_on(adapter.request_device(
        &wgpu::DeviceDescriptor {
            label: Some("isolated Metal world proof"),
            required_features: features,
            required_limits: wgpu::Limits::default(),
        },
        None,
    ))
    .ok()?;
    let device = std::sync::Arc::new(device);
    let queue = std::sync::Arc::new(queue);
    device.push_error_scope(wgpu::ErrorFilter::Validation);
    let fmt = format_color(packet.raster.key.color, features)?;
    let depth_fmt = format_depth(packet.raster.key.depth, features)??;
    let extent = wgpu::Extent3d {
        width: target.size[0],
        height: target.size[1],
        depth_or_array_layers: 1,
    };
    let texture = |format, usage| {
        device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage,
            view_formats: &[],
        })
    };
    let color = texture(
        fmt,
        wgpu::TextureUsages::RENDER_ATTACHMENT
            | wgpu::TextureUsages::COPY_SRC
            | wgpu::TextureUsages::COPY_DST,
    );
    if let Some(raw) = initial_color {
        queue.write_texture(
            wgpu::ImageCopyTexture {
                texture: &color,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            raw,
            wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some(4 * target.size[0]),
                rows_per_image: Some(target.size[1]),
            },
            extent,
        );
    }
    let depth = texture(
        depth_fmt,
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );
    let cv = color.create_view(&Default::default());
    let dv = depth.create_view(&Default::default());
    let edge = cube.levels[0].edge;
    let probe = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("six actual guest probe faces"),
        size: wgpu::Extent3d {
            width: edge,
            height: edge,
            depth_or_array_layers: 6,
        },
        mip_level_count: cube.levels.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: if cube.rgba8_srgb {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        },
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (level, mip) in cube.levels.iter().enumerate() {
        for (face, data) in mip.faces.iter().enumerate() {
            queue.write_texture(
                wgpu::ImageCopyTexture {
                    texture: &probe,
                    mip_level: level as u32,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: 0,
                        z: face as u32,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                data,
                wgpu::ImageDataLayout {
                    offset: 0,
                    bytes_per_row: Some(4 * mip.edge),
                    rows_per_image: Some(mip.edge),
                },
                wgpu::Extent3d {
                    width: mip.edge,
                    height: mip.edge,
                    depth_or_array_layers: 1,
                },
            );
        }
    }
    let mut shadow_cache = ShadowDepthUploadCache::new(device.clone(), queue.clone());
    let shadow_tex = if let Some(values) = shadow {
        let key = ShadowDepthKey {
            texture_id: 1,
            generation: 1,
            format: values.format,
            size: values.size,
        };
        let data = values.bytes;
        let tex = shadow_cache.get_or_upload(key, data)?;
        let again = shadow_cache.get_or_upload(key, data)?;
        assert!(std::sync::Arc::ptr_eq(&tex, &again));
        let changed = shadow_cache.get_or_upload(
            ShadowDepthKey {
                generation: 2,
                ..key
            },
            data,
        )?;
        assert!(!std::sync::Arc::ptr_eq(&tex, &changed));
        Some(changed)
    } else {
        None
    };
    let mut pipeline = WorldColorPipeline::new(device.clone())?;
    let cookie_upload = |spec: Option<WorldCookieTexture>,
                         source: Option<&[u8]>|
     -> Option<Option<wgpu::Texture>> {
        match (spec, source) {
            (None, None) => Some(None),
            (Some(s), Some(raw))
                if s.valid() && raw.len() == s.size[0] as usize * s.size[1] as usize * 4 =>
            {
                let size = wgpu::Extent3d {
                    width: s.size[0],
                    height: s.size[1],
                    depth_or_array_layers: 1,
                };
                let tex = device.create_texture(&wgpu::TextureDescriptor {
                    label: None,
                    size,
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: format_color(s.format, features)?,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                    view_formats: &[],
                });
                queue.write_texture(
                    wgpu::ImageCopyTexture {
                        texture: &tex,
                        mip_level: 0,
                        origin: wgpu::Origin3d::ZERO,
                        aspect: wgpu::TextureAspect::All,
                    },
                    raw,
                    wgpu::ImageDataLayout {
                        offset: 0,
                        bytes_per_row: Some(4 * s.size[0]),
                        rows_per_image: Some(s.size[1]),
                    },
                    size,
                );
                Some(Some(tex))
            }
            _ => None,
        }
    };
    let main = cookie_upload(packet.main_cookie, main_cookie)?;
    let atlas = cookie_upload(packet.atlas_cookie, atlas_cookie)?;
    let prepared = pipeline.prepare_with_cookies(
        packet,
        &probe,
        shadow_tex.as_deref(),
        main.as_ref(),
        atlas.as_ref(),
    )?;
    let prepare_ms = started.elapsed().as_secs_f64() * 1000.;
    let submit = Instant::now();
    let mut enc = device.create_command_encoder(&Default::default());
    {
        let c = target.clear_color;
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("real repeated world draws"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &cv,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: if initial_color.is_some() {
                        wgpu::LoadOp::Load
                    } else {
                        wgpu::LoadOp::Clear(wgpu::Color {
                            r: c[0],
                            g: c[1],
                            b: c[2],
                            a: c[3],
                        })
                    },
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: &dv,
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(target.clear_depth),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: (packet.raster.key.depth == 260).then_some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(9),
                    store: wgpu::StoreOp::Store,
                }),
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
        });
        for _ in 0..repetitions {
            prepared.record(&mut pass);
        }
    }
    queue.submit([enc.finish()]);
    let submit_ms = submit.elapsed().as_secs_f64() * 1000.;
    let wait = Instant::now();
    let (tx, rx) = mpsc::channel();
    queue.on_submitted_work_done(move || {
        let _ = tx.send(());
    });
    let deadline = wait + Duration::from_secs(5);
    loop {
        device.poll(wgpu::Maintain::Poll);
        match rx.try_recv() {
            Ok(()) => break,
            Err(mpsc::TryRecvError::Empty) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(1))
            }
            _ => return None,
        }
    }
    let wait_ms = wait.elapsed().as_secs_f64() * 1000.;
    let readback = Instant::now();
    let stride = (target.size[0] * 4 + 255) & !255;
    let rb = || {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(stride) * u64::from(target.size[1]),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
    };
    let cb = rb();
    let db = rb();
    let sb = (packet.raster.key.depth == 260).then(rb);
    let mut enc = device.create_command_encoder(&Default::default());
    for (tex, buffer, aspect) in [
        (&color, &cb, wgpu::TextureAspect::All),
        (&depth, &db, wgpu::TextureAspect::DepthOnly),
    ] {
        enc.copy_texture_to_buffer(
            wgpu::ImageCopyTexture {
                texture: tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect,
            },
            wgpu::ImageCopyBuffer {
                buffer,
                layout: wgpu::ImageDataLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(target.size[1]),
                },
            },
            extent,
        );
    }
    if let Some(ref sb) = sb {
        enc.copy_texture_to_buffer(
            wgpu::ImageCopyTexture {
                texture: &depth,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::StencilOnly,
            },
            wgpu::ImageCopyBuffer {
                buffer: sb,
                layout: wgpu::ImageDataLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: Some(target.size[1]),
                },
            },
            extent,
        );
    }
    queue.submit([enc.finish()]);
    let read = |b: &wgpu::Buffer, row_bytes: usize| -> Option<Vec<u8>> {
        let slice = b.slice(..);
        let (tx, rx) = mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            device.poll(wgpu::Maintain::Poll);
            match rx.try_recv() {
                Ok(Ok(())) => break,
                Err(mpsc::TryRecvError::Empty) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(1))
                }
                _ => return None,
            }
        }
        let data = slice.get_mapped_range();
        let pixels: Vec<u8> = data
            .chunks_exact(stride as usize)
            .flat_map(|r| r[..row_bytes].iter().copied())
            .collect();
        drop(data);
        b.unmap();
        Some(pixels)
    };
    let mut rgba = read(&cb, target.size[0] as usize * 4)?;
    let stencil = if let Some(ref s) = sb {
        Some(read(s, target.size[0] as usize)?)
    } else {
        None
    };
    let depths = read(&db, target.size[0] as usize * 4)?
        .chunks_exact(4)
        .map(|p| f32::from_le_bytes(p.try_into().unwrap()))
        .collect();
    let native_color = rgba.clone();
    if matches!(packet.raster.key.color, 80 | 81) {
        for p in rgba.chunks_exact_mut(4) {
            p.swap(0, 2);
        }
    }
    if let Some(e) = pollster::block_on(device.pop_error_scope()) {
        eprintln!("[metal gpu proof] {e:?}");
        return None;
    }
    Some(ProofOutput {
        rgba,
        native_color,
        depth: depths,
        stencil,
        adapter: format!("{} {:?}", info.name, info.backend),
        prepare_ms,
        submit_ms,
        wait_ms,
        readback_ms: readback.elapsed().as_secs_f64() * 1000.,
    })
}

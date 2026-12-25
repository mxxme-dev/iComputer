//! Source-verified Unity curved-world vertex variants.
//! Uniforms are laid out exactly as their merged Metal VGlobals block.
//! Fragment support and all additional wave/reflection shaders are separate.
use crate::metal::ui_shader::{half, signature};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Variant {
    Position, Color, Uv, UvColor, UvSt, UvStColor, UvScaleOffset,
    UvFogConstant, UvColorFogConstant, UvFog, UvStFog, UvColorFog, UvFogAdded,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum UvMode { None, Direct, St, ScaleOffset }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum FogMode { None, Zero, Constant, Linear, LinearAdded }

impl Variant {
    fn uv(self) -> UvMode {
        use Variant::*;
        match self {
            Position | Color => UvMode::None,
            UvSt | UvStColor | UvStFog => UvMode::St,
            UvScaleOffset => UvMode::ScaleOffset,
            _ => UvMode::Direct,
        }
    }
    fn fog(self) -> FogMode {
        use Variant::*;
        match self {
            Position | Color | UvScaleOffset => FogMode::None,
            UvFogConstant | UvColorFogConstant => FogMode::Constant,
            UvFog | UvStFog | UvColorFog => FogMode::Linear,
            UvFogAdded => FogMode::LinearAdded,
            _ => FogMode::Zero,
        }
    }
    pub(super) fn has_color(self) -> bool {
        matches!(self, Self::Color | Self::UvColor | Self::UvStColor | Self::UvColorFogConstant | Self::UvColorFog)
    }
    pub(super) fn uv_attribute(self) -> Option<usize> {
        (self.uv() != UvMode::None).then_some(1)
    }
    pub(super) fn color_attribute(self) -> Option<usize> {
        self.has_color().then_some(if self.uv() == UvMode::None { 1 } else { 2 })
    }
    pub(super) fn buffer_size(self) -> usize {
        use Variant::*;
        match self {
            UvScaleOffset => 160,
            UvSt | UvStColor => 176,
            UvFogConstant | UvColorFogConstant => 156,
            UvFog | UvColorFog => 168,
            UvFogAdded => 172,
            UvStFog => 192,
            _ => 152,
        }
    }
}

pub(super) fn classify(source: &str) -> Option<Variant> {
    use Variant::*;
    Some(match signature(source) {
        (2980, 0x9d90b803c610b6c3b8eead87933cfb9a) => Position,
        (3089, 0xb323e50bfdfa8d239c7e65b5da212bb6) => Color,
        (3142, 0x48a722bda966b3149850e43fd0f886a7) => Uv,
        (3259, 0x2805c97ad7fbd565d42a836d6fb1a0ff) => UvColor,
        (3221, 0x2805b858b16db0095da075136a0c5954) => UvSt,
        (3338, 0x8e92013e3b5894215c3b43f6cadc6180) => UvStColor,
        (3255, 0x0c4477924f25a6a43cfe5e219553b021) => UvScaleOffset,
        (3188, 0x256c38498a816d40ddf00219e20bec7e) => UvFogConstant,
        (3305, 0x19db4364372858b712d866ca011a9930) => UvColorFogConstant,
        (3426, 0x1ae2294ef2d6f7c001e7f131b0a378b2) => UvFog,
        (3505, 0x7aaed2dfb78cdca4db237952a08f85a5) => UvStFog,
        (3543, 0x5c7381a640b9f8a3babc0b344522c240) => UvColorFog,
        (3505, 0x0007525bd7337501fe14e6108d91e6b66) => UvFogAdded,
        _ => return None,
    })
}

fn floats<const N: usize>(b: &[u8], offset: usize) -> Option<[f32; N]> {
    let v = b.get(offset..offset.checked_add(N * 4)?)?;
    let out = std::array::from_fn(|i| f32::from_le_bytes(v[i * 4..i * 4 + 4].try_into().unwrap()));
    out.iter().all(|x| x.is_finite()).then_some(out)
}

type Matrix = [[f32; 4]; 4];
fn matrix(b: &[u8], offset: usize) -> Option<Matrix> {
    Some([floats(b,offset)?,floats(b,offset+16)?,floats(b,offset+32)?,floats(b,offset+48)?])
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Texcoord {
    Uv([f32; 2]),
    UvFog([f32; 3]),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Output {
    pub(super) position: [f32; 4],
    pub(super) color: Option<[f32; 4]>,
    pub(super) texcoord: Option<Texcoord>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct Uniforms {
    variant: Variant,
    projection: [f32; 4],
    // The guest builds VP*object first, not object*position first: preserving
    // this operation order avoids curvature cracks on adjoining geometry.
    combined: Matrix,
    bend: [f32; 2],
    fog: [f32; 4],
    multiplier: f32,
    st: [f32; 4],
    scale_offset: [f32; 2],
}

impl Uniforms {
    pub(super) fn read(variant: Variant, b: &[u8]) -> Option<Self> {
        if b.len() < variant.buffer_size() { return None; }
        let projection = floats(b,0)?;
        let object = matrix(b,16)?;
        let vp = matrix(b,80)?;
        let combined: Matrix = object.map(|c| std::array::from_fn(|i| {
            vp[3][i].mul_add(c[3],vp[2][i].mul_add(c[2],vp[0][i].mul_add(c[0],vp[1][i]*c[1])))
        }));
        let has_linear_fog = matches!(variant.fog(), FogMode::Linear | FogMode::LinearAdded);
        let bend_offset = if has_linear_fog { 160 } else { 144 };
        let fog = if has_linear_fog { floats(b,144)? } else { [0.;4] };
        let multiplier = if matches!(variant.fog(),FogMode::Constant | FogMode::LinearAdded) {
            floats::<1>(b,bend_offset+8)?[0]
        } else { 0. };
        let st = if variant.uv()==UvMode::St {
            floats(b, if has_linear_fog {176} else {160})?
        } else { [1.,1.,0.,0.] };
        let scale_offset = if variant.uv()==UvMode::ScaleOffset { floats(b,152)? } else {[1.,0.]};
        Some(Self { variant, projection, combined, bend: floats(b,bend_offset)?, fog,
            multiplier, st, scale_offset })
    }

    pub(super) fn shade(&self, p: [f32;4], uv: Option<[f32;4]>, color: Option<[f32;4]>) -> Option<Output> {
        let c=&self.combined;
        let clip: [f32;4] = std::array::from_fn(|i| {
            c[2][i].mul_add(p[2],c[0][i].mul_add(p[0],c[1][i]*p[1]))+c[3][i]
        });
        let sq = clip[3]*clip[3];
        let position = [sq.mul_add(self.bend[1],clip[0]),
            (sq*self.bend[0]).mul_add(self.projection[0],clip[1]),clip[2],clip[3]];
        let color = if self.variant.has_color() { Some(color?.map(half)) } else { None };
        let texcoord = match self.variant.uv() {
            UvMode::None => None,
            mode => {
                let t=uv?;
                let xy=match mode {
                    UvMode::Direct=>[t[0],t[1]],
                    UvMode::ScaleOffset=>[t[0],(t[1]+self.scale_offset[1])*self.scale_offset[0]],
                    UvMode::St=>[t[0].mul_add(self.st[0],self.st[2]),t[1].mul_add(self.st[1],self.st[3])],
                    UvMode::None=>unreachable!(),
                };
                match self.variant.fog() {
                    FogMode::None=>Some(Texcoord::Uv(xy)),
                    mode=>{
                        let fog=match mode {
                            FogMode::Zero=>0.,
                            FogMode::Constant=>self.multiplier,
                            FogMode::Linear | FogMode::LinearAdded=>{
                                if self.projection[1]==0. {return None;}
                                let depth=((1.-clip[2]/self.projection[1])*self.projection[2]).max(0.);
                                let f=depth.mul_add(self.fog[2],self.fog[3]);
                                if mode==FogMode::LinearAdded {f+self.multiplier}else{f}
                            }
                            FogMode::None=>unreachable!(),
                        };
                        Some(Texcoord::UvFog([xy[0],xy[1],fog]))
                    }
                }
            }
        };
        let finite_uv=match texcoord {
            None=>true,
            Some(Texcoord::Uv(v))=>v.iter().all(|x|x.is_finite()),
            Some(Texcoord::UvFog(v))=>v.iter().all(|x|x.is_finite()),
        };
        (finite_uv && position.iter().all(|x| x.is_finite()) &&
            color.is_none_or(|v|v.iter().all(|x|x.is_finite())))
            .then_some(Output {position,color,texcoord})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn put(b:&mut [u8],offset:usize,v:&[f32]){
        for(i,x)in v.iter().enumerate(){b[offset+4*i..offset+4*i+4].copy_from_slice(&x.to_le_bytes());}
    }
    fn setup(v:Variant)->Vec<u8>{
        let mut b=vec![0;v.buffer_size()];
        put(&mut b,0,&[-1.,2.,10.,0.]);
        for at in [16,80]{for i in 0..4{put(&mut b,at+i*20,&[1.]);}}
        put(&mut b,16+48,&[1.,2.,3.,1.]);
        if matches!(v.fog(),FogMode::Linear|FogMode::LinearAdded){
            put(&mut b,144,&[0.,0.,0.2,0.3]);
            put(&mut b,160,&[0.5,0.25]);
        }else{put(&mut b,144,&[0.5,0.25]);}
        b
    }
    #[test]
    fn bends_in_clip_space_before_projection_and_ignores_input_w(){
        let v=Variant::UvColor;
        let b=setup(v);
        let s=Uniforms::read(v,&b).unwrap();
        assert!(Uniforms::read(v,&b[..151]).is_none());
        let o=s.shade([2.,3.,4.,100.],Some([0.25,0.5,0.,0.]),Some([0.5;4])).unwrap();
        assert_eq!(o.position,[3.25,4.5,7.,1.]);
        assert_eq!(o.color,Some([0.5;4]));
        assert!(matches!(o.texcoord,Some(Texcoord::UvFog([0.25,0.5,0.]))));
        assert!(s.shade([0.;4],None,Some([1.;4])).is_none());
    }
    #[test]
    fn fog_uses_actual_projection_and_constant_block(){
        let v=Variant::UvFogAdded;
        let mut b=setup(v);
        put(&mut b,168,&[0.125]);
        let s=Uniforms::read(v,&b).unwrap();
        let o=s.shade([0.,0.,-2.,1.],Some([0.,0.,0.,0.]),None).unwrap();
        let Some(Texcoord::UvFog(t))=o.texcoord else{panic!("missing fog")};
        assert!((t[2]-(5f32.mul_add(0.2,0.3)+0.125)).abs()<1e-6);
    }
    #[test]
    fn unknown_shader_is_rejected(){assert!(classify("vertex A xlatMtlMain(){return A();}").is_none());}
}

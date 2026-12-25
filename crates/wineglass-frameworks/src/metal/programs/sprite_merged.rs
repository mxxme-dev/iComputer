//! Source-verified simple merged-block textured vertices. Preserve all
//! declared varyings and leave fragment pairing to the pipeline dispatcher.
use crate::metal::ui_shader::{half, signature};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Variant { Uv, UvColor, UvTint }

impl Variant {
    pub(super) fn buffer_size(self) -> usize {
        if self == Self::UvTint { 160 } else { 144 }
    }
    pub(super) fn uv_attribute(self) -> usize {
        if self == Self::Uv { 1 } else { 2 }
    }
    pub(super) fn color_attribute(self) -> Option<usize> {
        (self != Self::Uv).then_some(1)
    }
}

pub(super) fn classify(source: &str) -> Option<Variant> {
    match signature(source) {
        (1439, 0x09508abea9bea8218171e4acf79240946) => Some(Variant::Uv),
        (1548, 0x8f8cde4fb1059c74086e73993aa5f7a7) => Some(Variant::UvColor),
        (1707, 0x0f76d243582e80f433389f0538928254d) => Some(Variant::UvTint),
        _ => None,
    }
}

fn floats<const N: usize>(b:&[u8], i:usize)->Option<[f32;N]>{
    let b=b.get(i..i.checked_add(N*4)?)?;
    let out=std::array::from_fn(|j|f32::from_le_bytes(b[j*4..j*4+4].try_into().unwrap()));
    out.iter().all(|x|x.is_finite()).then_some(out)
}
type Matrix=[[f32;4];4];
fn matrix(b:&[u8],i:usize)->Option<Matrix>{
    Some([floats(b,i)?,floats(b,i+16)?,floats(b,i+32)?,floats(b,i+48)?])
}
fn widen_half(bits:u16)->f32{
    let sign=if bits&0x8000!=0{-1.}else{1.};
    let exp=(bits>>10)&31;
    let frac=bits&1023;
    match exp{
        0=>sign*frac as f32*(1./16_777_216.),
        31 if frac==0=>sign*f32::INFINITY,
        31=>f32::NAN,
        _=>sign*(1.+frac as f32/1024.)*2f32.powi(exp as i32-15),
    }
}
#[derive(Clone,Copy,Debug)]
pub(super) struct Uniforms{
    variant:Variant, object:Matrix, vp:Matrix, st:[f32;4], tint:Option<[f32;4]>,
}
#[derive(Clone,Copy,Debug)]
pub(super) struct Output{
    pub(super) position:[f32;4],
    pub(super) color:Option<[f32;4]>,
    pub(super) uv:[f32;2],
    pub(super) original_position:Option<[f32;4]>,
}
impl Uniforms{
    pub(super) fn read(variant:Variant,b:&[u8])->Option<Self>{
        if b.len()<variant.buffer_size(){return None;}
        let tint=if variant==Variant::UvTint{
            let c:[f32;4]=std::array::from_fn(|i|widen_half(u16::from_le_bytes(b[128+i*2..130+i*2].try_into().unwrap())));
            if !c.iter().all(|x|x.is_finite()){return None;}
            Some(c)
        }else{None};
        Some(Self{variant,object:matrix(b,0)?,vp:matrix(b,64)?,
            st:floats(b,if tint.is_some(){144}else{128})?,tint})
    }
    pub(super) fn shade(&self,p:[f32;4],uv:[f32;2],color:Option<[f32;4]>)->Option<Output>{
        let m=&self.object;
        let world:[f32;4]=std::array::from_fn(|i|
            m[2][i].mul_add(p[2],m[0][i].mul_add(p[0],p[1]*m[1][i]))+m[3][i]);
        let m=&self.vp;
        let position=std::array::from_fn(|i|
            m[3][i].mul_add(world[3],m[2][i].mul_add(world[2],m[0][i].mul_add(world[0],world[1]*m[1][i]))));
        let color=match self.variant{
            Variant::Uv=>None,
            Variant::UvColor=>Some(color?.map(half)),
            Variant::UvTint=>{
                let c=color?;
                let t=self.tint?;
                Some(std::array::from_fn(|i|half(c[i]*t[i])))
            }
        };
        let uv=[uv[0].mul_add(self.st[0],self.st[2]),uv[1].mul_add(self.st[1],self.st[3])];
        (position.iter().chain(&uv).all(|x|x.is_finite()) &&
            color.is_none_or(|v|v.iter().all(|x|x.is_finite())))
            .then_some(Output{position,color,uv,original_position:(self.variant==Variant::UvTint).then_some(p)})
    }
}
#[cfg(test)]
mod tests{
    use super::*;
    fn put(b:&mut [u8],i:usize,v:&[f32]){
        for(j,x)in v.iter().enumerate(){b[i+j*4..i+j*4+4].copy_from_slice(&x.to_le_bytes());}
    }
    #[test]
    fn merged_sprite_matrix_layout_and_half_tint(){
        let variant=Variant::UvTint;
        let mut b=vec![0;variant.buffer_size()];
        for at in [0,64]{for i in 0..4{put(&mut b,at+i*20,&[1.]);}}
        put(&mut b,48,&[1.,2.,3.,1.]);
        for i in 0..4{b[128+i*2..130+i*2].copy_from_slice(&0x3800u16.to_le_bytes());}
        b[136..144].fill(0xff);
        put(&mut b,144,&[2.,3.,0.25,0.5]);
        let u=Uniforms::read(variant,&b).unwrap();
        let o=u.shade([2.,3.,4.,100.],[0.25,0.5],Some([0.5;4])).unwrap();
        assert_eq!(o.position,[3.,5.,7.,1.]);
        assert_eq!(o.uv,[0.75,2.]);
        assert_eq!(o.color,Some([0.25;4]));
        assert_eq!(o.original_position,Some([2.,3.,4.,100.]));
        assert!(u.shade([0.;4],[0.;2],None).is_none());
        assert!(Uniforms::read(variant,&b[..159]).is_none());
    }
    #[test]
    fn uv_only_does_not_invent_vertex_color(){
        let variant=Variant::Uv;
        let mut b=vec![0;144];
        for at in [0,64]{for i in 0..4{put(&mut b,at+i*20,&[1.]);}}
        put(&mut b,128,&[1.,1.,0.,0.]);
        let o=Uniforms::read(variant,&b).unwrap().shade([0.,0.,0.,1.],[0.2,0.3],None).unwrap();
        assert_eq!(o.color,None);
        assert_eq!(o.original_position,None);
        assert_eq!(variant.color_attribute(),None);
        assert!(!classify("vertex A xlatMtlMain(){return A();}").is_some());
    }
}

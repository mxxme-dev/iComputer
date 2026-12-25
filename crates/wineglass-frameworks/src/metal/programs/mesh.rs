//! Software execution of untextured, per-vertex color programs. Pair only
//! matching varyings. All constants come from the encoded guest bindings.
use super::Stage;
use crate::metal::ui_shader::{half, signature, Vertex};
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::metal) enum Layout {
    Legacy,
    Graph,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::metal) enum Color {
    Legacy,
    Opaque,
    Multiply,
    Tint,
    Mix,
    Rgba,
    Gray,
}

pub(super) fn classify(source: &str) -> Option<Stage> {
    use Color::*;
    Some(match signature(source) {
        (2059, 0xcf8d9626c0e9cd10be2cca8e789da5d6) => Stage::MeshVertex(Layout::Legacy),
        (2576, 0x6321a9cc6d0511a8ab9c60d1b8094823) => Stage::MeshVertex(Layout::Graph),
        (530, 0x1978393185281aef6a1a370b4724f395) => Stage::MeshFragment(Legacy),
        (586, 0xd6d106d00a99889368a55a9de53f037a) | (586, 0xfad521fffb63d49d5f37bf52c919fb5a) => {
            Stage::MeshFragment(Opaque)
        }
        (1059, 0xc88beff2f226566e77d0688bd1494080) => Stage::MeshFragment(Multiply),
        (1044, 0x5f35eb946af2a91bbea9b3d567edeebe) => Stage::MeshFragment(Tint),
        (1178, 0x04d91e0a657f2eba7cea457ad7a29e1e) => Stage::MeshFragment(Mix),
        (938, 0x95270db8ad69c7cc7475dce47cf16f87) => Stage::MeshFragment(Rgba),
        (639, 0xd1bde3074ec1e2fd39bee57b24e90af6) => Stage::MeshFragment(Gray),
        _ => return None,
    })
}
impl Layout {
    pub(super) fn compatible(self, op: Color) -> bool {
        (self == Self::Legacy) == (op == Color::Legacy)
    }
    pub(super) fn slots(self) -> (u64, u64, u64) {
        // The legacy frame block places view-projection after 17 float4 values.
        match self {
            Self::Legacy => (0, 1, 272),
            Self::Graph => (1, 0, 0),
        }
    }
}
impl Color {
    pub(super) fn offset(self) -> Option<u64> {
        match self {
            Self::Multiply | Self::Mix | Self::Rgba => Some(0),
            Self::Tint => Some(16),
            _ => None,
        }
    }
    pub(in crate::metal) fn shade(self, c: [f32; 4], k: [f32; 4]) -> [f32; 4] {
        std::array::from_fn(|i| {
            half(match self {
                Self::Legacy => c[i],
                Self::Rgba => c[i] * k[i],
                _ if i == 3 => 1.,
                Self::Gray => c[0] * 0.222 + c[1] * 0.707 + c[2] * 0.071,
                Self::Opaque => c[i],
                Self::Tint | Self::Multiply => c[i] * k[i],
                Self::Mix => k[3].mul_add(k[i] - c[i], c[i]),
            })
        })
    }
}
pub(super) fn vector(b: &[u8]) -> Option<[f32; 4]> {
    let mut v = [0.; 4];
    for (x, p) in v.iter_mut().zip(b.get(..16)?.chunks_exact(4)) {
        *x = f32::from_le_bytes(p.try_into().ok()?);
        if !x.is_finite() {
            return None;
        }
    }
    Some(v)
}
type Matrix = [[f32; 4]; 4];
fn matrix(b: &[u8]) -> Option<Matrix> {
    Some([
        vector(b)?,
        vector(b.get(16..)?)?,
        vector(b.get(32..)?)?,
        vector(b.get(48..)?)?,
    ])
}
fn transform(m: &Matrix, p: [f32; 4]) -> [f32; 4] {
    std::array::from_fn(|i| {
        let a = m[0][i].mul_add(p[0], m[1][i] * p[1]);
        let b = m[2][i].mul_add(p[2], a);
        m[3][i].mul_add(p[3], b)
    })
}
pub(super) struct Transform {
    layout: Layout,
    object: Matrix,
    camera: Matrix,
}
impl Transform {
    pub(super) fn read(layout: Layout, object: &[u8], camera: &[u8]) -> Option<Self> {
        Some(Self {
            layout,
            object: matrix(object)?,
            camera: matrix(camera)?,
        })
    }
    pub(super) fn shade(&self, p: [f32; 4], mut color: [f32; 4]) -> Vertex {
        let mut world = transform(&self.object, [p[0], p[1], p[2], 1.]);
        match self.layout {
            Layout::Graph => world[3] = 1.,
            Layout::Legacy => color = color.map(|v| half(v).clamp(0., 1.)),
        }
        Vertex {
            pos: transform(&self.camera, world),
            color,
            uv: [0.; 2],
            mask: [0.; 4],
            uv2: [0.; 2],
            extra: 0.,
            aux: [0.; 6],
            field: [0.; 4],
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matrices_are_column_major_and_projection_follows_object() {
        let mut m = [[0f32; 4]; 4];
        for i in 0..4 {
            m[i][i] = 1.;
        }
        let mut v = m;
        m[3][0] = 0.5;
        v[0][0] = 2.;
        let t = Transform {
            object: m,
            camera: v,
            layout: Layout::Graph,
        };
        let out = t.shade([0.25, 0., 0.75, 0.], [1.; 4]);
        assert_eq!(out.pos, [1.5, 0., 0.75, 1.]);
        assert!(!Layout::Legacy.compatible(Color::Opaque));
        assert_eq!(
            Color::Mix.shade([0., 1., 0., 0.], [1., 0., 0., 0.25]),
            [0.25, 0.75, 0., 1.]
        );
        assert!(matrix(&[0; 63]).is_none());
    }
}

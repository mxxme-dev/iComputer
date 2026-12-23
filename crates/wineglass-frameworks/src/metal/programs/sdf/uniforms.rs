//! Decode only fields consumed by these known stages. Errors contain layout
//! metadata, not uniform values; the execution probe decides whether to log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::metal::programs) struct Error {
    pub slot: u8,
    pub byte: usize,
    pub field: &'static str,
    pub rule: &'static str,
}
#[derive(Clone, Copy)]
pub(super) struct Block<'a>(pub &'a [u8], pub u8);
impl Block<'_> {
    pub(super) fn err(self, byte: usize, field: &'static str, rule: &'static str) -> Error {
        Error {
            slot: self.1,
            byte,
            field,
            rule,
        }
    }
    fn words<const N: usize>(
        self,
        byte: usize,
        field: &'static str,
        clamp_clip: bool,
    ) -> Result<[f32; N], Error> {
        let mut out = [0.; N];
        for (i, x) in out.iter_mut().enumerate() {
            let at = byte + i * 4;
            let w = self
                .0
                .get(at..at + 4)
                .ok_or_else(|| self.err(at, field, "field-out-of-bounds"))?;
            let n = f32::from_le_bytes(w.try_into().unwrap());
            // The implemented vertex shader bounds this field before use. Infinities
            // have finite endpoints; leave unordered NaNs outside our supported path.
            if clamp_clip && !n.is_nan() {
                *x = n.clamp(-2e10, 2e10);
            } else if n.is_finite() {
                *x = n;
            } else {
                return Err(self.err(at, field, "non-finite"));
            }
        }
        Ok(out)
    }
    pub(super) fn scalar(self, byte: usize, field: &'static str) -> Result<f32, Error> {
        Ok(self.words::<1>(byte, field, false)?[0])
    }
    pub(super) fn vec4(self, byte: usize, field: &'static str) -> Result<[f32; 4], Error> {
        self.words(byte, field, false)
    }
    pub(super) fn clip(self, byte: usize) -> Result<[f32; 4], Error> {
        self.words(byte, "clip-rect", true)
    }
    pub(super) fn mat(self, byte: usize, field: &'static str) -> Result<[[f32; 4]; 4], Error> {
        let a = self.words::<16>(byte, field, false)?;
        Ok(std::array::from_fn(|i| {
            std::array::from_fn(|j| a[i * 4 + j])
        }))
    }
}

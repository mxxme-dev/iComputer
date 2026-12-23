# Vendored ASTC decoder

Upstream: astc-decode 0.3.1 by Weiyi Wang, https://github.com/wwylele/astc-decode (Apache-2.0). The original copyright and license are retained. The original C++ decoder attribution is preserved in src/lib.rs.

Wineglass modification: LDR interpolated UNORM16 is converted through the truncated half-precision intermediate before nearest-ties-even UNORM8 output. The cache hook is opt-in and limited to the validated guest decoder ABI/default FP control; malformed or unsupported inputs use the original guest decoder. Upstream image fixtures are intentionally not vendored; integration guard and synthetic decoder tests live in wineglass-frameworks. No game assets are included.

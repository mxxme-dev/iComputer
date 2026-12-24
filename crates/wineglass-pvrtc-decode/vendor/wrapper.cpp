// Wineglass ABI adapter. All dimensions and lengths are verified in Rust.
#include "PVRTDecompress.h"
extern "C" uint32_t wineglass_pvrtc_decode(const uint32_t* data, uint32_t two_bit,
    uint32_t width, uint32_t height, uint8_t* output) noexcept {
    try { return pvr::PVRTDecompressPVRTC(data, two_bit, width, height, output); }
    catch (...) { return 0; }
}

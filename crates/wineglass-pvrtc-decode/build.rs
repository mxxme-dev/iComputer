fn main() {
    println!("cargo:rerun-if-changed=vendor/PVRTDecompress.cpp");
    println!("cargo:rerun-if-changed=vendor/PVRTDecompress.h");
    println!("cargo:rerun-if-changed=vendor/wrapper.cpp");
    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .file("vendor/PVRTDecompress.cpp")
        .file("vendor/wrapper.cpp")
        .compile("wineglass_pvrtc");
}

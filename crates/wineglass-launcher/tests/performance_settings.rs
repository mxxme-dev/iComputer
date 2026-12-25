use std::{
    fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};
use wineglass_launcher::{AstcMode, LaunchPlan, NetworkMode, Preferences};

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "wineglass-performance-settings-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&path).unwrap();
        fs::write(path.join("fixture.ipa"), b"not executed").unwrap();
        Self(path)
    }
    fn plan(&self, prefs: &Preferences) -> anyhow::Result<LaunchPlan> {
        LaunchPlan::new(
            &std::env::current_exe().unwrap(),
            &self.0.join("fixture.ipa"),
            prefs,
        )
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        for name in ["fixture.ipa", "prefs.json"] {
            let _ = fs::remove_file(self.0.join(name));
        }
        let _ = fs::remove_dir(&self.0);
    }
}

#[test]
fn old_preferences_preserve_current_compatibility_and_explicit_old_flags() {
    let f = Fixture::new();
    let path = f.0.join("prefs.json");
    fs::write(
        &path,
        br#"{
        "audio":false,"screen":"720x405",
        "experimental_fast_cpu_pairs":true,
        "experimental_effect_performance":true,
        "experimental_wide_vulkan_batch":true,
        "experimental_resident_plain":true,
        "debug_logging":true
    }"#,
    )
    .unwrap();
    let legacy = Preferences::load(&path).unwrap();
    assert_eq!(legacy.astc_mode, AstcMode::Off);
    assert_eq!(legacy.metal_raster_threads, 1);
    let p = f.plan(&legacy).unwrap();
    let env = p.environment();
    assert_eq!(env["WINEGLASS_FAST_PAIR_PROBE"], "1");
    assert_eq!(env["WINEGLASS_FAST_SCALAR_FP_MEMORY"], "1");
    assert_eq!(env["WINEGLASS_EXPERIMENTAL_INDEXED_ENDPOINT_CACHE"], "1");
    for absent in [
        "WINEGLASS_FAST_WORKER_SLICE",
        "WINEGLASS_FAST_AUDIO_DSP",
        "WINEGLASS_FAST_GC_SCAN",
        "WINEGLASS_FAST_BIT_REVERSE",
        "WINEGLASS_FAST_INLINE_BITSET_COMPARE",
        "WINEGLASS_NATIVE_SWIFT_ARC",
        "WINEGLASS_SUBWAY_ASTC_CACHE",
        "WINEGLASS_ASTC_CACHE",
        "WINEGLASS_ASTC_NATIVE",
        "WINEGLASS_METAL_GPU_BATCH",
        "WINEGLASS_METAL_RASTER_THREADS",
        "WINEGLASS_EXPERIMENTAL_WIDE_VULKAN_BATCH",
        "WINEGLASS_EXPERIMENTAL_RESIDENT_PLAIN",
        "WINEGLASS_EXPERIMENTAL_REUSE_EFFECT_READBACK",
        "WINEGLASS_ENABLE_AUDIO",
    ] {
        assert!(!env.contains_key(absent), "{absent}");
    }
    assert!(p.arguments().iter().any(|a| a == "--debug"));
}

#[test]
fn preview_round_trips_and_reset_does_not_change_other_preferences() {
    let f = Fixture::new();
    let mut baseline = Preferences {
        screen: "960x540".into(),
        audio: false,
        high_density: false,
        network_mode: NetworkMode::ApprovedHosts,
        public_hosts: vec!["game.example.com".into()],
        experimental_sampled_uv_effects: true,
        experimental_vulkan_fbo: true,
        experimental_resident_present: true,
        experimental_resident_plain: true,
        profile_asset_loading: true,
        experimental_native_swift_arc: true,
        debug_logging: true,
        ..Preferences::default()
    };
    let expected = baseline.clone();
    let old = f.plan(&baseline).unwrap();
    baseline.set_acceleration_preview(true);
    let path = f.0.join("prefs.json");
    baseline.save(&path).unwrap();
    let mut restored = Preferences::load(&path).unwrap();
    assert_eq!(restored, baseline);
    let new = f.plan(&restored).unwrap();
    assert_eq!(new.arguments(), old.arguments());
    for (key, value) in old.environment() {
        assert_eq!(new.environment().get(key), Some(value));
    }
    for enabled in [
        "WINEGLASS_FAST_AUDIO_DSP",
        "WINEGLASS_FAST_BIT_REVERSE",
        "WINEGLASS_FAST_INLINE_BITSET_COMPARE",
        "WINEGLASS_SUBWAY_ASTC_CACHE",
        "WINEGLASS_NATIVE_SWIFT_ARC",
    ] {
        assert_eq!(new.environment()[enabled], "1");
    }
    assert!(!new.environment().contains_key("WINEGLASS_ENABLE_AUDIO"));
    restored.set_acceleration_preview(false);
    assert_eq!(restored, expected);
    assert_eq!(f.plan(&restored).unwrap().environment(), old.environment());
}

#[test]
fn new_accelerators_and_swift_compatibility_can_be_selected_independently() {
    let f = Fixture::new();
    let mut prefs = Preferences {
        experimental_fast_bit_reverse: true,
        experimental_native_swift_arc: true,
        astc_mode: AstcMode::VerifiedCache,
        ..Preferences::default()
    };
    let path = f.0.join("prefs.json");
    prefs.save(&path).unwrap();
    assert_eq!(Preferences::load(&path).unwrap(), prefs);
    let plan = f.plan(&prefs).unwrap();
    for enabled in [
        "WINEGLASS_FAST_BIT_REVERSE",
        "WINEGLASS_NATIVE_SWIFT_ARC",
        "WINEGLASS_ASTC_CACHE",
        "WINEGLASS_SUBWAY_ASTC_CACHE",
    ] {
        assert_eq!(plan.environment()[enabled], "1");
    }
    assert!(!plan
        .environment()
        .contains_key("WINEGLASS_FAST_INLINE_BITSET_COMPARE"));
    assert!(!plan.environment().contains_key("WINEGLASS_ASTC_NATIVE"));
    assert!(!plan.arguments().iter().any(|a| a == "--debug"));
    prefs.experimental_fast_bit_reverse = false;
    prefs.experimental_fast_inline_bitset_compare = true;
    prefs.experimental_native_swift_arc = false;
    let plan = f.plan(&prefs).unwrap();
    assert_eq!(
        plan.environment()["WINEGLASS_FAST_INLINE_BITSET_COMPARE"],
        "1"
    );
    assert!(!plan
        .environment()
        .contains_key("WINEGLASS_FAST_BIT_REVERSE"));
    assert!(!plan
        .environment()
        .contains_key("WINEGLASS_NATIVE_SWIFT_ARC"));
}

#[test]
fn guard_dependencies_and_validate_raster_worker_count() {
    let f = Fixture::new();
    let mut p = Preferences::default();
    p.experimental_fast_worker_slice = true;
    p.experimental_wide_vulkan_batch = true;
    p.experimental_resident_plain = true;
    p.experimental_effect_performance = true;
    p.experimental_metal_gpu_batch = true;
    p.astc_mode = AstcMode::NativeAndCache;
    p.profile_guest_callbacks = true;
    let gated = f.plan(&p).unwrap();
    let env = gated.environment();
    assert_eq!(env["WINEGLASS_METAL_GPU_BATCH"], "1");
    for absent in [
        "WINEGLASS_FAST_WORKER_SLICE",
        "WINEGLASS_ASTC_CACHE",
        "WINEGLASS_SUBWAY_ASTC_CACHE",
        "WINEGLASS_ASTC_NATIVE",
        "WINEGLASS_EXPERIMENTAL_WIDE_VULKAN_BATCH",
        "WINEGLASS_EXPERIMENTAL_RESIDENT_PLAIN",
        "WINEGLASS_EXPERIMENTAL_REUSE_EFFECT_READBACK",
    ] {
        assert!(!env.contains_key(absent), "{absent}");
    }
    p.experimental_fast_instruction_slice = true;
    p.experimental_vulkan_fbo = true;
    p.experimental_resident_present = true;
    p.profile_guest_callbacks = false;
    let active = f.plan(&p).unwrap();
    for enabled in [
        "WINEGLASS_FAST_WORKER_SLICE",
        "WINEGLASS_ASTC_CACHE",
        "WINEGLASS_SUBWAY_ASTC_CACHE",
        "WINEGLASS_ASTC_NATIVE",
        "WINEGLASS_EXPERIMENTAL_WIDE_VULKAN_BATCH",
        "WINEGLASS_EXPERIMENTAL_RESIDENT_PLAIN",
        "WINEGLASS_EXPERIMENTAL_REUSE_EFFECT_READBACK",
    ] {
        assert_eq!(active.environment()[enabled], "1");
    }
    for count in 0..=5 {
        p.metal_raster_threads = count;
        let result = f.plan(&p);
        if count == 0 || count > 4 {
            assert!(result.is_err());
        } else if count == 1 {
            assert!(!result
                .unwrap()
                .environment()
                .contains_key("WINEGLASS_METAL_RASTER_THREADS"));
        } else {
            assert_eq!(
                result.unwrap().environment()["WINEGLASS_METAL_RASTER_THREADS"],
                count.to_string()
            );
        }
    }
}

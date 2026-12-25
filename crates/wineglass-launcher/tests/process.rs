use std::{
    fs,
    path::PathBuf,
    process::Command,
    time::{SystemTime, UNIX_EPOCH},
};
use wineglass_launcher::{AstcMode, LaunchPlan, Preferences};

fn isolated_dir() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "wineglass-fake-child-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&path).unwrap();
    path
}

#[test]
fn fake_runtime_receives_only_typed_settings_and_one_quoted_ipa() {
    let dir = isolated_dir();
    let exe = dir.join(if cfg!(windows) {
        "capture.exe"
    } else {
        "capture"
    });
    let source = dir.join("capture.rs");
    fs::write(
        &source,
        r#"
        fn main(){
            for a in std::env::args_os().skip(1){println!("arg:{}",a.to_string_lossy());}
            for (k,v) in std::env::vars(){
                if k.to_ascii_uppercase().starts_with("WINEGLASS_"){println!("env:{k}={v}");}
            }
        }
    "#,
    )
    .unwrap();
    let rustc = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    let compiled = Command::new(rustc)
        .arg(&source)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(
        compiled.status.success(),
        "{}",
        String::from_utf8_lossy(&compiled.stderr)
    );
    let ipa = dir.join("Some Game & more!.ipa");
    fs::write(&ipa, b"not loaded by the fake runtime").unwrap();
    let options = Preferences {
        window_scale: 125,
        vsync: false,
        status: false,
        clock24: false,
        audio: true,
        wasapi: true,
        startup_steps: Some(500_000_000),
        live_display_timeout_ms: Some(30_000),
        trace_rejected_shaders: true,
        profile_asset_loading: true,
        profile_guest_callbacks: true,
        experimental_sampled_uv_effects: true,
        experimental_vulkan_fbo: true,
        ..Preferences::default()
    };
    let stale = "WINEGLASS_FAKE_STALE_PROBE";
    std::env::set_var(stale, "must not reach the child");
    let captured = LaunchPlan::new(&exe, &ipa, &options)
        .unwrap()
        .command()
        .output();
    std::env::remove_var(stale);
    let captured = captured.unwrap();
    assert!(captured.status.success());
    let output = String::from_utf8(captured.stdout).unwrap();
    let lines = output.lines().collect::<Vec<_>>();
    let argv: Vec<_> = lines
        .iter()
        .copied()
        .filter(|l| l.starts_with("arg:"))
        .collect();
    assert_eq!(
        argv,
        [format!("arg:{}", ipa.canonicalize().unwrap().display())]
    );
    for expected in [
        "WINEGLASS_WINDOW_SCALE=125",
        "WINEGLASS_VSYNC=0",
        "WINEGLASS_STATUS_BAR=0",
        "WINEGLASS_CLOCK_24H=0",
        "WINEGLASS_ENABLE_AUDIO=1",
        "WINEGLASS_OFFLINE=1",
        "WINEGLASS_STARTUP_STEP_LIMIT=500000000",
        "WINEGLASS_LIVE_DISPLAY_TIMEOUT_MS=30000",
        "WINEGLASS_SHADER_DRAW_TRACE=1",
        "WINEGLASS_RESOURCE_PHASE_TRACE=1",
        "WINEGLASS_GUEST_CALLBACK_PROFILE=1",
        "WINEGLASS_EXPERIMENTAL_SAMPLED_UV_EFFECTS=1",
        "WINEGLASS_VULKAN_FBO_PROBE=1",
        "WINEGLASS_GUEST_SCALE=2",
    ] {
        assert!(
            lines.contains(&format!("env:{expected}").as_str()),
            "{output}"
        );
    }
    if cfg!(windows) {
        assert!(
            lines.contains(&"env:WINEGLASS_AUDIO_BACKEND=wasapi"),
            "{output}"
        );
    }
    assert!(!output.contains(stale), "{output}");
    let budget = "WINEGLASS_STARTUP_STEP_LIMIT";
    std::env::set_var(budget, "199");
    let watchdog = "WINEGLASS_LIVE_DISPLAY_TIMEOUT_MS";
    std::env::set_var(watchdog, "60000");
    let default = LaunchPlan::new(&exe, &ipa, &Preferences::default())
        .unwrap()
        .command()
        .output();
    std::env::remove_var(budget);
    std::env::remove_var(watchdog);
    let default = String::from_utf8(default.unwrap().stdout).unwrap();
    assert!(!default.contains(budget) && !default.contains(watchdog));
    let acceleration = [
        "WINEGLASS_FAST_INSTRUCTION_SLICE",
        "WINEGLASS_FAST_WORKER_SLICE",
        "WINEGLASS_FAST_PAIR_PROBE",
        "WINEGLASS_FAST_SCALAR_FP_MEMORY",
        "WINEGLASS_FAST_STRING_PATHS",
        "WINEGLASS_FAST_GC_SCAN",
        "WINEGLASS_FAST_BIT_REVERSE",
        "WINEGLASS_FAST_INLINE_BITSET_COMPARE",
        "WINEGLASS_FAST_AUDIO_DSP",
        "WINEGLASS_ASTC_CACHE",
        "WINEGLASS_SUBWAY_ASTC_CACHE",
        "WINEGLASS_ASTC_NATIVE",
        "WINEGLASS_METAL_GPU_BATCH",
        "WINEGLASS_METAL_RASTER_THREADS",
    ];
    let excluded = [
        "WINEGLASS_FAST_DECODED_BLOCKS",
        "WINEGLASS_FAST_LEAF_MASK",
        "WINEGLASS_TRACE_SCRATCH_PRESSURE",
    ];
    let compatibility = ["WINEGLASS_NATIVE_SWIFT_ARC"];
    for key in acceleration
        .iter()
        .chain(excluded.iter())
        .chain(compatibility.iter())
    {
        std::env::set_var(key, "untrusted");
    }
    let capture = |prefs: &Preferences| {
        let out = LaunchPlan::new(&exe, &ipa, prefs)
            .unwrap()
            .command()
            .output()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8(out.stdout).unwrap()
    };
    let mut prefs = Preferences::default();
    let default = capture(&prefs);
    for key in acceleration
        .iter()
        .chain(excluded.iter())
        .chain(compatibility.iter())
    {
        assert!(!default.contains(key), "{default}");
    }
    prefs.set_acceleration_preview(true);
    let fast = capture(&prefs);
    for key in acceleration {
        let value = if key == "WINEGLASS_METAL_RASTER_THREADS" {
            "4"
        } else {
            "1"
        };
        assert!(
            fast.lines()
                .any(|line| line == format!("env:{key}={value}")),
            "{fast}"
        );
    }
    assert!(excluded
        .iter()
        .chain(compatibility.iter())
        .all(|key| !fast.contains(key)));
    assert!(fast.lines().any(|line| line == "env:WINEGLASS_OFFLINE=1"));
    assert_eq!(
        fast.lines()
            .filter(|line| line.starts_with("arg:"))
            .collect::<Vec<_>>(),
        [format!("arg:{}", ipa.canonicalize().unwrap().display())]
    );
    prefs.experimental_fast_instruction_slice = false;
    prefs.astc_mode = AstcMode::VerifiedCache;
    prefs.experimental_native_swift_arc = true;
    let gated = capture(&prefs);
    assert!(!gated.contains("WINEGLASS_FAST_WORKER_SLICE"));
    assert!(!gated.contains("WINEGLASS_ASTC_NATIVE"));
    assert!(gated
        .lines()
        .any(|line| line == "env:WINEGLASS_ASTC_CACHE=1"));
    assert!(gated
        .lines()
        .any(|line| line == "env:WINEGLASS_SUBWAY_ASTC_CACHE=1"));
    assert!(gated
        .lines()
        .any(|line| line == "env:WINEGLASS_NATIVE_SWIFT_ARC=1"));
    prefs.profile_guest_callbacks = true;
    let profiling = capture(&prefs);
    assert!(!profiling.contains("WINEGLASS_ASTC_CACHE"));
    assert!(!profiling.contains("WINEGLASS_ASTC_NATIVE"));
    assert!(!profiling.contains("WINEGLASS_SUBWAY_ASTC_CACHE"));
    assert!(profiling
        .lines()
        .any(|line| line == "env:WINEGLASS_NATIVE_SWIFT_ARC=1"));
    for key in acceleration
        .iter()
        .chain(excluded.iter())
        .chain(compatibility.iter())
    {
        std::env::remove_var(key);
    }
    let invalid_watchdog = Preferences {
        live_display_timeout_ms: Some(60_001),
        ..Preferences::default()
    };
    assert!(LaunchPlan::new(&exe, &ipa, &invalid_watchdog).is_err());
    let invalid = Preferences {
        startup_steps: Some(500_000_001),
        ..Preferences::default()
    };
    assert!(LaunchPlan::new(&exe, &ipa, &invalid).is_err());
    // Check the actual launcher -> runtime argv, not just the stored preference.
    let debug = Preferences {
        debug_logging: true,
        ..Preferences::default()
    };
    let observed = LaunchPlan::new(&exe, &ipa, &debug)
        .unwrap()
        .command()
        .output()
        .unwrap();
    assert!(observed.status.success());
    let observed = String::from_utf8(observed.stdout).unwrap();
    assert!(
        observed.lines().any(|line| line == "arg:--debug"),
        "{observed}"
    );
    assert!(
        observed
            .lines()
            .any(|line| line == "env:WINEGLASS_OFFLINE=1"),
        "{observed}"
    );
    assert!(!observed
        .lines()
        .any(|line| line.starts_with("env:WINEGLASS_TRACE_EXCEPTION=")));
    for file in [ipa, exe, source] {
        fs::remove_file(file).unwrap();
    }
    // The Windows linker can emit a PDB next to the fake runtime.
    let pdb = dir.join("capture.pdb");
    if pdb.exists() {
        fs::remove_file(pdb).unwrap();
    }
    fs::remove_dir(dir).unwrap();
}

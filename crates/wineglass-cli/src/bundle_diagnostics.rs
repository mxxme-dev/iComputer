//! Defaults for an explicitly requested bundle debug report. The desktop
//! launcher passes a typed --debug option; a manual CLI keeps its overrides.
use std::ffi::{OsStr, OsString};
use std::process::Command;

const FLAGS: &[&str] = &[
    "WINEGLASS_GLES_PRESENT_SUMMARY",
    "WINEGLASS_RESOURCE_PHASE_TRACE",
    "WINEGLASS_HOST_FRAME_TRACE",
    "WINEGLASS_FRAME_STUTTER_TRACE",
    "WINEGLASS_AUDIO_TRACE",
    "WINEGLASS_GUEST_NETWORK_TRACE",
    "WINEGLASS_CRASH_SUMMARY",
    "WINEGLASS_TRACE_MEMORY_FAULT",
    "WINEGLASS_UI_TRACE",
    "WINEGLASS_TRACE_OBJC_ALLOC",
    "WINEGLASS_CALLBACK_PC_BINS",
    "WINEGLASS_TRACE_SCRATCH_PRESSURE",
    "WINEGLASS_TRACE_SUBWAY_BOOTSTRAP",
];

pub(crate) fn configure(
    worker: &mut Command,
    args: &[String],
    mut inherited: impl FnMut(&str) -> Option<OsString>,
) -> bool {
    let debug = args.iter().any(|a| a == "--debug")
        || inherited("WINEGLASS_DEBUG_REPORT").as_deref() == Some(OsStr::new("1"));
    worker.arg("--bundle-worker");
    worker.args(args.iter().filter(|a| a.as_str() != "--debug"));
    if debug {
        for &name in FLAGS {
            // Do not widen a selected target, replace an explicit opt-out,
            // or rewrite any inherited value, including non-Unicode ones.
            if inherited(name).is_none() {
                worker.env(name, "1");
            }
        }
    }
    debug
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn args() -> Vec<String> {
        vec![
            "Some Game & more!.ipa".into(),
            "--headless".into(),
            "--allow-public-host=game.example.com".into(),
        ]
    }
    fn envs(c: &Command) -> BTreeMap<String, Option<String>> {
        c.get_envs()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect()
    }
    #[test]
    fn bundle_debug_off_does_not_change_arguments_or_environment() {
        for marker in [None, Some("0"), Some("yes")] {
            let a = args();
            let mut c = Command::new("not-executed");
            assert!(!configure(&mut c, &a, |k| (k == "WINEGLASS_DEBUG_REPORT")
                .then(|| marker)
                .flatten()
                .map(Into::into)));
            assert_eq!(
                c.get_args().collect::<Vec<_>>(),
                ["--bundle-worker", &a[0], &a[1], &a[2]]
            );
            assert!(envs(&c).is_empty());
        }
    }
    #[test]
    fn bundle_debug_requests_only_bounded_worker_diagnostics() {
        for switch in [true, false] {
            let mut a = args();
            if switch {
                a.push("--debug".into());
            }
            let mut c = Command::new("not-executed");
            assert!(configure(&mut c, &a, |k| {
                (!switch && k == "WINEGLASS_DEBUG_REPORT").then(|| OsString::from("1"))
            }));
            assert_eq!(
                c.get_args().collect::<Vec<_>>(),
                ["--bundle-worker", &a[0], &a[1], &a[2]]
            );
            let env = envs(&c);
            assert_eq!(env.len(), FLAGS.len());
            for flag in FLAGS {
                assert_eq!(env[*flag].as_deref(), Some("1"));
            }
            for raw in [
                "WINEGLASS_TRACE",
                "WINEGLASS_TRACE_EXCEPTION",
                "WINEGLASS_TRACE_THREAD_STARTUP",
                "WINEGLASS_GUEST_CALLBACK_PROFILE",
                "WINEGLASS_VERBOSE_ASSETS",
                "WINEGLASS_OFFLINE",
                "WINEGLASS_TRACE_BZERO_BYTES",
            ] {
                assert!(!env.contains_key(raw));
            }
        }
    }
    #[test]
    fn bundle_debug_preserves_explicit_worker_overrides() {
        let mut a = args();
        a.push("--debug".into());
        let mut c = Command::new("not-executed");
        assert!(configure(&mut c, &a, |k| match k {
            "WINEGLASS_UI_TRACE" => Some("0".into()),
            "WINEGLASS_TRACE_MEMORY_FAULT" => Some("0x1000".into()),
            "WINEGLASS_CALLBACK_PC_BINS" => Some(OsString::new()),
            _ => None,
        }));
        let env = envs(&c);
        // No child override: Command inherits the exact parent value.
        for k in [
            "WINEGLASS_UI_TRACE",
            "WINEGLASS_TRACE_MEMORY_FAULT",
            "WINEGLASS_CALLBACK_PC_BINS",
        ] {
            assert!(!env.contains_key(k));
        }
        assert_eq!(env["WINEGLASS_CRASH_SUMMARY"].as_deref(), Some("1"));
    }
}

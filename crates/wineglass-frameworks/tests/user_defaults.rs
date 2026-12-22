//! Exercise the actual selectors Unity uses. All fixture data is synthetic.
#[cfg(windows)]
mod tests {
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::{
            atomic::{AtomicU64, Ordering},
            Arc, Mutex,
        },
    };
    use wineglass_frameworks::{install_framework_stubs, AppContainer, FrameworkState};
    use wineglass_runtime::{stubs::StubOutcome, GuestMemory, StubRegistry};

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "wineglass-defaults-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&dir).unwrap();
            fs::create_dir(dir.join("Library")).unwrap();
            fs::create_dir(dir.join("Library/Preferences")).unwrap();
            Self(dir)
        }
        fn file(&self) -> PathBuf {
            self.0.join("Library/Preferences/org.example.fixture.plist")
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_file(self.file());
            let _ = fs::remove_dir(self.0.join("Library/Preferences"));
            let _ = fs::remove_dir(self.0.join("Library"));
            let _ = fs::remove_dir(&self.0);
        }
    }

    struct Guest {
        s: Arc<Mutex<FrameworkState>>,
        r: StubRegistry,
        m: GuestMemory,
    }
    impl Guest {
        fn new(root: &Path) -> Self {
            let mut s = FrameworkState::new();
            s.container = Some(AppContainer {
                id: "org.example.fixture".into(),
                root: root.to_owned(),
                files: Default::default(),
                landscape: false,
                hidden: false,
            });
            let s = Arc::new(Mutex::new(s));
            let mut r = StubRegistry::new();
            install_framework_stubs(&mut r, s.clone());
            Self {
                s,
                r,
                m: GuestMemory::new(),
            }
        }
        fn msg(&mut self, obj: u64, name: &str, a: u64, b: u64, fp: u64) -> StubOutcome {
            let sel = self.s.lock().unwrap().objc.intern_selector(name);
            self.r
                .dispatch_fp(
                    "_objc_msgSend",
                    [obj, sel, a, b, 0, 0, 0, 0],
                    [fp, 0, 0, 0, 0, 0, 0, 0],
                    0,
                    0,
                    0,
                    [0; 31],
                    &mut self.m,
                )
                .unwrap()
        }
        fn send(&mut self, obj: u64, sel: &str, a: u64, b: u64) -> u64 {
            match self.msg(obj, sel, a, b, 0) {
                StubOutcome::Return(x) => x,
                other => panic!("unexpected {other:?}"),
            }
        }
        fn store(&mut self) -> u64 {
            let c = self
                .s
                .lock()
                .unwrap()
                .objc
                .class_handle("NSUserDefaults")
                .unwrap();
            self.send(c, "standardUserDefaults", 0, 0)
        }
        fn string(&mut self, s: &str) -> u64 {
            let mut f = self.s.lock().unwrap();
            let o = f.objc.alloc_object("NSString");
            f.strings.insert(o, s.into());
            o
        }
        fn get(&mut self, d: u64, key: &str) -> u64 {
            let k = self.string(key);
            self.send(d, "valueForKey:", k, 0)
        }
    }

    #[test]
    fn scalar_playerprefs_round_trip_per_app_without_seeding_the_first_session() {
        let home = Fixture::new();
        let other = Fixture::new();
        let mut g = Guest::new(&home.0);
        let d = g.store();
        assert_ne!(d, 0);
        assert_eq!(g.store(), d);
        assert_eq!(g.get(d, "FirstSessionStartUtc"), 0);
        assert!(!home.file().exists());
        let raw = g.string("level@name");
        let at = g.string("@");
        let underscore = g.string("_");
        let key = g.send(
            raw,
            "stringByReplacingOccurrencesOfString:withString:",
            at,
            underscore,
        );
        assert_eq!(g.s.lock().unwrap().get_string(key), Some("level_name"));
        let val = g.string("River");
        g.send(d, "setObject:forKey:", val, key);
        let k = g.string("count");
        g.send(d, "setInteger:forKey:", (-12i64) as u64, k);
        let k = g.string("speed");
        g.msg(d, "setFloat:forKey:", k, 0, 1.25f32.to_bits() as u64);
        assert_eq!(g.send(d, "synchronize", 0, 0), 1);
        drop(g);

        let mut g = Guest::new(&home.0);
        let d = g.store();
        let strval = g.get(d, "level_name");
        assert_eq!(g.s.lock().unwrap().get_string(strval), Some("River"));
        let n = g.get(d, "count");
        assert_eq!(g.send(n, "intValue", 0, 0), (-12i32) as u32 as u64);
        let fp = g.get(d, "speed");
        assert_eq!(
            g.msg(fp, "floatValue", 0, 0, 0),
            StubOutcome::ReturnFloat(1.25f32.to_bits() as u64)
        );
        let ty = g.send(fp, "objCType", 0, 0);
        assert_eq!(g.m.read_cstring(ty, 8).unwrap(), "d");
        let k = g.string("level_name");
        g.send(d, "removeObjectForKey:", k, 0);
        let mut other_guest = Guest::new(&other.0);
        let od = other_guest.store();
        assert_eq!(other_guest.get(od, "count"), 0);
        let mut g = Guest::new(&home.0);
        let d = g.store();
        assert_eq!(g.get(d, "level_name"), 0);
        assert_eq!(g.get(d, "FirstSessionStartUtc"), 0);
    }

    #[test]
    fn corrupt_existing_preferences_are_not_overwritten() {
        let home = Fixture::new();
        fs::write(home.file(), b"not a plist").unwrap();
        let mut g = Guest::new(&home.0);
        let d = g.store();
        let k = g.string("count");
        g.send(d, "setInteger:forKey:", 6, k);
        assert_eq!(g.send(d, "synchronize", 0, 0), 0);
        assert_eq!(fs::read(home.file()).unwrap(), b"not a plist".to_vec());
    }
}

//! Bundle contents stay in memory. Archive paths are never used as host paths.
use anyhow::{bail, ensure, Context, Result};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, BufReader, Cursor, Read, Seek, SeekFrom},
    path::Path,
};
use wineglass_frameworks::AppContainer;

type Files = BTreeMap<String, Vec<u8>>;
const LIMIT: u64 = 512 * 1024 * 1024;

fn insert(files: &mut Files, name: &str, reader: impl Read, budget: &mut u64) -> Result<()> {
    ensure!(
        files.len() < 50000
            && name.len() < 4096
            && !name.contains(['\\', ':', '\0'])
            && name.split('/').all(|c| !matches!(c, "" | "." | "..")),
        "unsafe or excessive bundle entry {name:?}"
    );
    let mut bytes = Vec::new();
    reader.take(*budget + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= *budget,
        "bundle exceeds 512 MiB in-memory limit"
    );
    *budget -= bytes.len() as u64;
    ensure!(
        files.insert(name.into(), bytes).is_none(),
        "duplicate entry {name}"
    );
    Ok(())
}

fn directory(root: &Path) -> Result<Files> {
    let mut pending = vec![root.to_owned()];
    let mut files = Files::new();
    let mut budget = LIMIT;
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let ty = entry.file_type()?;
            let path = entry.path();
            if ty.is_dir() {
                pending.push(path);
                continue;
            }
            ensure!(
                ty.is_file(),
                "unsupported link or special file {}",
                path.display()
            );
            let name = path
                .strip_prefix(root)?
                .to_str()
                .context("non-UTF8 path")?
                .replace(std::path::MAIN_SEPARATOR, "/");
            insert(&mut files, &name, fs::File::open(path)?, &mut budget)?;
        }
    }
    Ok(files)
}

// ZIP local headers often seek only a few bytes before reading the payload.
// Keep those seeks inside a bounded buffer instead of discarding read-ahead.
const ZIP_READ_BUFFER: usize = 64 * 1024;
struct ArchiveReader<R> {
    inner: BufReader<R>,
    position: u64,
}
impl<R: Read + Seek> ArchiveReader<R> {
    fn new(mut reader: R) -> io::Result<Self> {
        let position = reader.stream_position()?;
        Ok(Self {
            inner: BufReader::with_capacity(ZIP_READ_BUFFER, reader),
            position,
        })
    }
}
impl<R: Read + Seek> Read for ArchiveReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.position += n as u64;
        Ok(n)
    }
}
impl<R: Read + Seek> Seek for ArchiveReader<R> {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let target = match pos {
            SeekFrom::Start(n) => Some(n),
            SeekFrom::Current(n) => self.position.checked_add_signed(n),
            SeekFrom::End(n) => {
                self.position = self.inner.seek(SeekFrom::End(n))?;
                return Ok(self.position);
            }
        };
        let target = target.ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        let relative = i128::from(target) - i128::from(self.position);
        if relative.abs() <= self.inner.capacity() as i128 {
            self.inner.seek_relative(relative as i64)?;
            self.position = target;
        } else {
            self.position = self.inner.seek(SeekFrom::Start(target))?;
        }
        Ok(self.position)
    }
    fn stream_position(&mut self) -> io::Result<u64> {
        Ok(self.position)
    }
}

fn archive(reader: impl Read + std::io::Seek) -> Result<Files> {
    let mut zip = zip::ZipArchive::new(ArchiveReader::new(reader)?).context("invalid IPA zip")?;
    let mut roots = zip.file_names().filter_map(|n| {
        let mut parts = n.strip_prefix("Payload/")?.split('/');
        let app = parts.next()?;
        (app.ends_with(".app") && parts.next() == Some("Info.plist") && parts.next().is_none())
            .then(|| format!("Payload/{app}/"))
    });
    let prefix = roots
        .next()
        .context("missing Payload/<App>.app/Info.plist")?;
    ensure!(roots.next().is_none(), "ambiguous IPA with multiple apps");
    drop(roots);
    let mut files = Files::new();
    let mut budget = LIMIT;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        if entry.is_dir() {
            continue;
        }
        let Some(name) = entry.name().strip_prefix(&prefix).map(str::to_owned) else {
            continue;
        };
        ensure!(!entry.is_symlink(), "unsupported IPA symlink {name}");
        insert(&mut files, &name, &mut entry, &mut budget)?;
    }
    Ok(files)
}

fn image(bytes: &[u8], kind: u32) -> Result<wineglass_macho::MachO> {
    let m = wineglass_macho::parse(bytes)?;
    ensure!(
        m.platform == Some(2),
        "expected iphoneos (platform 2), found {:?}",
        m.platform
    );
    ensure!(
        m.file_type == kind,
        "wrong Mach-O file type {}, expected {kind}",
        m.file_type
    );
    Ok(m)
}

pub(crate) fn info(bytes: &[u8]) -> Result<(String, String, bool, bool)> {
    let plist = plist::Value::from_reader(Cursor::new(bytes))?;
    let d = plist
        .as_dictionary()
        .context("Info.plist must be a dictionary")?;
    let field = |key: &str| {
        d.get(key)
            .and_then(|v| v.as_string())
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .with_context(|| format!("missing {key}"))
    };
    let id = field("CFBundleIdentifier")?;
    ensure!(id.len()<=200 && id.split('.').all(|s|!s.is_empty() && s.bytes().all(|b|b.is_ascii_alphanumeric() || b==b'-')),"unsafe CFBundleIdentifier");
    let exe = field("CFBundleExecutable")?;
    ensure!(
        !exe.contains(['/', '\\', ':', '\0']) && !matches!(exe.as_str(), "." | ".."),
        "invalid CFBundleExecutable"
    );
    if let Some(platforms) = d.get("CFBundleSupportedPlatforms") {
        ensure!(
            platforms
                .as_array()
                .is_some_and(|a| a.iter().any(|v| v.as_string() == Some("iPhoneOS"))),
            "Info.plist does not support iPhoneOS"
        );
    }
    let first = d
        .get("UIInterfaceOrientation")
        .and_then(|v| v.as_string())
        .or_else(|| {
            d.get("UISupportedInterfaceOrientations")?
                .as_array()?
                .first()?
                .as_string()
        });
    let landscape = first.is_some_and(|s| s.starts_with("UIInterfaceOrientationLandscape"));
    let hidden = d
        .get("UIStatusBarHidden")
        .and_then(|v| v.as_boolean())
        .unwrap_or(false);
    Ok((id, exe, landscape, hidden))
}

fn inspect_resources(
    files: &Files,
    verbose_assets: bool,
    mut log: impl FnMut(std::fmt::Arguments<'_>),
) -> Result<()> {
    let mut indexed = 0;
    for (name, data) in files {
        if name.ends_with(".dylib")
            || name
                .rsplit_once(".framework/")
                .is_some_and(|(base, leaf)| base.rsplit('/').next() == Some(leaf))
        {
            image(data, 6).with_context(|| format!("embedded library {name}"))?;
            log(format_args!(
                "[bundle] validated embedded library {name}, dynamic linking unsupported"
            ));
        }
        if name.contains(".storyboardc/")
            || matches!(
                name.rsplit('.').next(),
                Some(
                    "car"
                        | "xcassets"
                        | "storyboard"
                        | "xib"
                        | "nib"
                        | "png"
                        | "jpg"
                        | "jpeg"
                        | "heic"
                )
            )
        {
            indexed += 1;
            if verbose_assets {
                log(format_args!(
                    "[bundle] resource indexed (decoding not checked): {name:?}"
                ));
            }
        }
    }
    if indexed != 0 {
        log(format_args!(
            "[bundle] indexed {indexed} image/UI resource entries (decoding not checked)"
        ));
    }
    Ok(())
}

/// Unity's small launcher opens the engine through NSBundle instead of
/// linking it as a dependency. Prelink only that explicitly referenced image.
/// Other embedded libraries remain inert.
pub fn link_engine(
    main: &mut wineglass_macho::MachO,
    data: &mut Vec<u8>,
    app: &AppContainer,
) -> Result<bool> {
    let Some(bytes) = app
        .files
        .get("Frameworks/UnityFramework.framework/UnityFramework")
    else {
        return Ok(false);
    };
    let literal = b"/Frameworks/UnityFramework.framework\0";
    if !data.windows(literal.len()).any(|s| s == literal) {
        return Ok(false);
    }
    let info = app
        .files
        .get("Frameworks/UnityFramework.framework/Info.plist")
        .context("missing engine Info.plist")?;
    let plist = plist::Value::from_reader(Cursor::new(info.as_slice()))?;
    ensure!(
        plist
            .as_dictionary()
            .and_then(|d| d.get("NSPrincipalClass"))
            .and_then(|v| v.as_string())
            == Some("UnityFramework"),
        "unexpected engine principal class"
    );
    let mut engine = image(bytes, 6)?;
    ensure!(
        !engine.is_encrypted() && engine.cpu_type == main.cpu_type && engine.has_chained_fixups,
        "unsupported UnityFramework image"
    );
    const BASE: u64 = 0x1_2000_0000;
    ensure!(
        main.segments
            .iter()
            .all(|s| s.vmaddr.saturating_add(s.vmsize) <= BASE)
            && engine
                .segment_by_name("__TEXT")
                .is_some_and(|s| s.vmaddr == 0),
        "unsupported engine layout"
    );
    let start = data
        .len()
        .checked_sub(main.thin_offset)
        .context("invalid main offset")?
        + engine.thin_offset;
    let mut total = 0;
    for seg in &mut engine.segments {
        total = seg.vmsize.saturating_add(total);
        ensure!(
            total <= LIMIT
                && seg.vmaddr.saturating_add(seg.vmsize) <= LIMIT
                && seg.filesize <= seg.vmsize
                && seg.fileoff.saturating_add(seg.filesize)
                    <= bytes.len().saturating_sub(engine.thin_offset) as u64,
            "invalid engine segment"
        );
        seg.vmaddr += BASE;
        seg.fileoff += start as u64;
    }
    let mapped = |addr: u64, size: u64| {
        engine.segments.iter().any(|s| {
            addr >= s.vmaddr - BASE && addr.saturating_add(size) <= s.vmaddr - BASE + s.vmsize
        })
    };
    for sec in &mut engine.sections {
        ensure!(
            mapped(sec.addr, sec.size),
            "invalid engine section {}",
            sec.name
        );
        sec.addr += BASE;
        if sec.offset != 0 {
            sec.offset = sec
                .offset
                .checked_add(start.try_into()?)
                .context("invalid section offset")?;
        }
    }
    for bind in &mut engine.imports {
        if let Some(slot) = &mut bind.slot_vmaddr {
            ensure!(mapped(*slot, 8), "invalid engine bind");
            *slot += BASE;
        }
        if bind.library_ordinal > 0 {
            bind.library_ordinal += main.libraries.len() as i64;
        }
    }
    for rebase in &mut engine.rebases {
        ensure!(
            mapped(rebase.slot_vmaddr, 8) && rebase.target_vmaddr <= LIMIT,
            "invalid engine rebase"
        );
        rebase.slot_vmaddr += BASE;
        rebase.target_vmaddr += BASE;
    }
    for symbol in &mut engine.symbols {
        if !symbol.is_undefined && symbol.section_ordinal != 0 {
            symbol.value = symbol
                .value
                .checked_add(BASE)
                .context("engine symbol overflow")?;
        }
    }
    main.segments.extend(engine.segments);
    main.sections.extend(engine.sections);
    main.symbols.extend(engine.symbols);
    main.rebases.extend(engine.rebases);
    main.imports.extend(engine.imports);
    main.libraries.extend(engine.libraries);
    data.extend_from_slice(bytes);
    eprintln!("[bundle] mapped UnityFramework at {BASE:#x}");
    Ok(true)
}

// Explicitly separate repeatable headless diagnostic profiles from installed
// containers. A profile is a restricted component, never an arbitrary path.
fn container_root(base: &Path, id: &str, profile: Option<&str>) -> Result<std::path::PathBuf> {
    if let Some(profile) = profile {
        ensure!(
            !profile.is_empty()
                && profile.len() <= 64
                && profile
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "invalid diagnostic profile name"
        );
        Ok(base
            .join("test-profiles")
            .join(format!("test-{profile}"))
            .join(format!("app-{id}")))
    } else {
        Ok(base.join("containers").join(format!("app-{id}")))
    }
}

pub fn load(path: &Path, test_profile: Option<&str>) -> Result<(Vec<u8>, Option<AppContainer>)> {
    let extract_start = std::env::var_os("WINEGLASS_RESOURCE_PHASE_TRACE")
        .is_some_and(|value| value == "1")
        .then(std::time::Instant::now);
    let mut files = match path
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
        .as_str()
    {
        "ipa" => archive(fs::File::open(path)?)?,
        "app" => directory(path)?,
        _ => return Ok((fs::read(path)?, None)),
    };
    let extract_elapsed = extract_start.map(|start| start.elapsed());
    let index_start = extract_elapsed.map(|_| std::time::Instant::now());
    let (id, exe, landscape, hidden) =
        info(files.get("Info.plist").context("missing Info.plist")?)?;
    let bytes = files
        .remove(&exe)
        .with_context(|| format!("missing executable {exe}"))?;
    let main = image(&bytes, 2).with_context(|| exe.clone())?;
    let verbose_assets =
        std::env::var_os("WINEGLASS_VERBOSE_ASSETS").is_some_and(|value| value == "1");
    inspect_resources(&files, verbose_assets, |line| eprintln!("{line}"))?;
    if let Some((extract, index)) = extract_elapsed.zip(index_start) {
        let resource_bytes: usize = files.values().map(Vec::len).sum();
        eprintln!(
            "[wineglass:resource] bundle resources={}, asset_bytes={resource_bytes}, extract_ms={:.2}, inspect_ms={:.2}",
            files.len(),
            extract.as_secs_f64() * 1000.0,
            index.elapsed().as_secs_f64() * 1000.0
        );
    }
    for lib in &main.libraries {
        if let Some(rel) = lib
            .strip_prefix("@rpath/")
            .map(|v| format!("Frameworks/{v}"))
            .or_else(|| lib.strip_prefix("@executable_path/").map(String::from))
        {
            if !files.contains_key(&rel) && lib.starts_with("@rpath/libswift") {
                continue;
            }
            if std::env::var_os("WINEGLASS_STRICT_IMPORTS").is_some() {
                bail!("unsupported dynamic link {lib}")
            }
            eprintln!(
                "[bundle] library {lib:?} left unloaded. Resolving imports through the runtime."
            );
        }
    }
    let base = directories::ProjectDirs::from("", "Wineglass", "Wineglass")
        .context("no user data directory")?;
    let root = container_root(base.data_local_dir(), &id, test_profile)?;
    for sub in ["Documents", "Library", "Library/Preferences", "tmp"] {
        fs::create_dir_all(root.join(sub))?;
    }
    eprintln!(
        "[bundle] {id} / {exe}, {} resources, container {}",
        files.len(),
        root.display()
    );
    Ok((
        bytes,
        Some(AppContainer {
            id,
            root,
            files: files
                .into_iter()
                .map(|(name, bytes)| (name, std::sync::Arc::new(bytes)))
                .collect(),
            landscape,
            hidden,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    fn ipa(entries: &[&str]) -> Cursor<Vec<u8>> {
        let mut z = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for name in entries {
            z.start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            z.write_all(b"test").unwrap();
        }
        z.finish().unwrap()
    }
    #[test]
    fn diagnostic_profile_separates_app_data_and_rejects_paths() {
        let base = Path::new("profile-base");
        let normal = container_root(base, "example.app", None).unwrap();
        let test = container_root(base, "example.app", Some("subway-replay1")).unwrap();
        assert_eq!(normal, base.join("containers").join("app-example.app"));
        assert_eq!(
            test,
            base.join("test-profiles")
                .join("test-subway-replay1")
                .join("app-example.app")
        );
        assert_ne!(normal, test);
        for bad in ["", "..", "../user", "a/b", "a\\b", "C:host"] {
            assert!(container_root(base, "example.app", Some(bad)).is_err());
        }
    }
    #[test]
    fn ipa_scope() {
        let files = archive(ipa(&[
            "Payload/Test.app/Info.plist",
            "Payload/Test.app/en.lproj/text",
            "Other/ignored",
        ]))
        .unwrap();
        assert_eq!(files.len(), 2);
        assert_eq!(files["en.lproj/text"], b"test");
        assert!(archive(ipa(&[
            "Payload/Test.app/Info.plist",
            "Payload/Test.app/../escape"
        ]))
        .is_err());
        assert!(archive(ipa(&[
            "Payload/Test.app/Info.plist",
            "Payload/Other.app/Info.plist"
        ]))
        .is_err());
        assert!(archive(ipa(&["Info.plist"])).is_err());
    }
    #[test]
    fn plist_paths() {
        for (id, exe, ok) in [
            ("org.test.App", "Run", true),
            ("../app", "Run", false),
            ("org.test", "../Run", false),
        ] {
            let mut d = plist::Dictionary::new();
            d.insert("CFBundleIdentifier".into(), id.into());
            d.insert("CFBundleExecutable".into(), exe.into());
            let mut b = Vec::new();
            plist::Value::Dictionary(d)
                .to_writer_binary(&mut b)
                .unwrap();
            assert_eq!(info(&b).is_ok(), ok);
        }
    }
    #[test]
    fn asset_index_default_reports_one_count_without_per_asset_names() {
        let mut files = Files::new();
        for n in 0..3123 {
            files.insert(format!("assets/test-{n:04}.png"), vec![1, 2]);
        }
        files.insert("Main.storyboardc/TestView".into(), vec![3]);
        files.insert("Sound.ogg".into(), vec![4]);
        let mut lines = Vec::new();
        inspect_resources(&files, false, |line| lines.push(line.to_string())).unwrap();
        assert_eq!(lines.len(), 1, "routine per-resource lines must be quiet");
        assert_eq!(
            lines[0],
            "[bundle] indexed 3124 image/UI resource entries (decoding not checked)"
        );
        assert_eq!(files.len(), 3125);
        assert_eq!(files["assets/test-0520.png"], [1, 2]);
        assert_eq!(files["Sound.ogg"], [4]);
    }

    #[test]
    fn asset_index_verbose_details_and_embedded_library_warnings_stay_available() {
        let dylib = [
            0xfeedfacfu32,
            0x0100000c,
            0,
            6,
            1,
            24,
            0,
            0,
            0x32,
            24,
            2,
            0,
            0,
            0,
        ]
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .collect();
        let mut files = Files::from([
            ("Frameworks/Test.dylib".into(), dylib),
            ("assets/example.png".into(), vec![1]),
        ]);
        let warning = "[bundle] validated embedded library Frameworks/Test.dylib, dynamic linking unsupported";
        let summary = "[bundle] indexed 1 image/UI resource entries (decoding not checked)";
        let mut log = Vec::new();
        inspect_resources(&files, false, |line| log.push(line.to_string())).unwrap();
        assert_eq!(log, [warning, summary]);

        log.clear();
        inspect_resources(&files, true, |line| log.push(line.to_string())).unwrap();
        assert_eq!(
            log,
            [
                warning,
                "[bundle] resource indexed (decoding not checked): \"assets/example.png\"",
                summary,
            ]
        );

        files.insert("Frameworks/Broken.dylib".into(), vec![0]);
        for verbose in [false, true] {
            let error = inspect_resources(&files, verbose, |_| {}).unwrap_err();
            assert_eq!(
                error.to_string(),
                "embedded library Frameworks/Broken.dylib"
            );
        }
    }

    #[test]
    fn require_device_build() {
        for platform in [2u32, 7, 1] {
            let bytes: Vec<_> = [
                0xfeedfacf, 0x0100000c, 0, 2, 1, 24, 0, 0, 0x32, 24, platform, 0, 0, 0,
            ]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect();
            assert_eq!(image(&bytes, 2).is_ok(), platform == 2);
        }
    }

    #[test]
    fn ipa_reader_reuses_buffer_on_sequential_local_headers() {
        use std::{cell::Cell, rc::Rc};

        struct CountReads {
            inner: Cursor<Vec<u8>>,
            counts: Rc<(Cell<usize>, Cell<usize>)>,
        }

        impl Read for CountReads {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.counts.0.set(self.counts.0.get() + 1);
                self.inner.read(buf)
            }
        }

        impl Seek for CountReads {
            fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
                self.counts.1.set(self.counts.1.get() + 1);
                self.inner.seek(pos)
            }
        }

        let mut names = vec!["Payload/Test.app/Info.plist".to_owned()];
        names.extend((0..512).map(|i| format!("Payload/Test.app/assets/{i:04}.bin")));
        let borrowed: Vec<&str> = names.iter().map(String::as_str).collect();
        let counts = Rc::new((Cell::new(0), Cell::new(0)));
        let files = archive(CountReads {
            inner: ipa(&borrowed),
            counts: counts.clone(),
        })
        .unwrap();
        assert_eq!(files.len(), names.len());
        assert_eq!(files["Info.plist"], b"test");
        assert_eq!(files["assets/0511.bin"], b"test");
        assert!(counts.0.get() < 64, "underlying reads: {}", counts.0.get());
        assert!(counts.1.get() < 64, "underlying seeks: {}", counts.1.get());
    }

    #[test]
    fn ipa_reader_rejects_corrupted_payload_crc() {
        let path = "Payload/Test.app/Info.plist";
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        writer
            .start_file(
                path,
                zip::write::SimpleFileOptions::default()
                    .compression_method(zip::CompressionMethod::Stored),
            )
            .unwrap();
        writer.write_all(b"test").unwrap();
        let mut bytes = writer.finish().unwrap().into_inner();
        let mut metadata = zip::ZipArchive::new(Cursor::new(bytes.as_slice())).unwrap();
        let start = metadata.by_name(path).unwrap().data_start();
        bytes[start as usize] ^= 0xFF;
        assert!(archive(Cursor::new(bytes)).is_err());
    }

    #[test]
    fn bounded_ipa_reader_preserves_seek_and_cursor_semantics() {
        let first = ZIP_READ_BUFFER as u64;
        let mut data = vec![0; ZIP_READ_BUFFER * 3];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        let mut reader = ArchiveReader::new(Cursor::new(data.clone())).unwrap();
        assert_eq!(reader.seek(SeekFrom::Start(first)).unwrap(), first);
        let mut bytes = [0; 8];
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, data[first as usize..first as usize + 8]);
        assert_eq!(reader.seek(SeekFrom::Current(-4)).unwrap(), first + 4);
        reader.read_exact(&mut bytes).unwrap();
        assert_eq!(bytes, data[first as usize + 4..first as usize + 12]);
        assert_eq!(
            reader.seek(SeekFrom::End(-2)).unwrap(),
            data.len() as u64 - 2
        );
        assert!(reader.read_exact(&mut bytes).is_err());
        assert_eq!(reader.stream_position().unwrap(), data.len() as u64);
        assert!(reader
            .seek(SeekFrom::Current(-(data.len() as i64) - 1))
            .is_err());
        assert_eq!(reader.stream_position().unwrap(), data.len() as u64);
    }
}

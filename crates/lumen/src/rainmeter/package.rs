//! Installs `.rmskin` packages (a zip with an `RMSKIN.ini` and a `Skins/` folder) into the
//! Skins folder, so skins downloaded from the internet can be imported without Rainmeter.

use std::io::{Read, Seek};
use std::path::Path;

use super::ini::{decode, Ini};

#[derive(Debug, Default, PartialEq)]
pub struct Installed {
    pub name: String,
    /// The skin the package says to load first, e.g. `Summit\Time\Time.ini`.
    pub load: Option<String>,
    pub files: usize,
    /// The package ships plugins (DLLs); Lumen can't run those, so they are not installed.
    pub has_plugins: bool,
}

pub fn install(package: &Path, skins_root: &Path) -> Result<Installed, String> {
    let file = std::fs::File::open(package).map_err(|e| format!("cannot open {}: {e}", package.display()))?;
    extract(file, skins_root)
}

fn extract<R: Read + Seek>(reader: R, skins_root: &Path) -> Result<Installed, String> {
    let mut zip = zip::ZipArchive::new(reader).map_err(|e| format!("not a skin package: {e}"))?;
    let mut out = Installed::default();

    if let Ok(mut f) = zip.by_name("RMSKIN.ini") {
        // The manifest is UTF-16 in most packages.
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        let ini = Ini::parse(&decode(&bytes));
        if let Some(s) = ini.section("rmskin") {
            out.name = s.get("Name").unwrap_or_default().trim().to_string();
            out.load = s.get("Load").map(|l| l.trim().replace('/', "\\")).filter(|l| !l.is_empty());
        }
    }

    for i in 0..zip.len() {
        let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
        // enclosed_name rejects absolute paths and `..` (zip-slip).
        let Some(path) = entry.enclosed_name() else { continue };
        let mut parts = path.components();
        let top = parts.next().map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
        match top.as_str() {
            "plugins" => out.has_plugins = true,
            "skins" if !entry.is_dir() => {
                let rest: std::path::PathBuf = parts.collect();
                // Only plain names: no `..`, roots or drive prefixes anywhere in the path.
                let plain = rest.components().all(|c| matches!(c, std::path::Component::Normal(_)));
                if rest.as_os_str().is_empty() || !plain {
                    continue;
                }
                let dest = skins_root.join(rest);
                if let Some(dir) = dest.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
                }
                let mut f = std::fs::File::create(&dest).map_err(|e| format!("cannot write {}: {e}", dest.display()))?;
                std::io::copy(&mut entry, &mut f).map_err(|e| e.to_string())?;
                out.files += 1;
            }
            _ => {}
        }
    }
    if out.files == 0 {
        return Err("the package has no skins in it".into());
    }
    if out.name.is_empty() {
        out.name = "skin".into();
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn package(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let opt = zip::write::SimpleFileOptions::default();
            for (name, data) in entries {
                w.start_file(*name, opt).unwrap();
                w.write_all(data).unwrap();
            }
            w.finish().unwrap();
        }
        let mut bytes = buf.into_inner();
        // .rmskin packages carry a small footer after the zip data.
        bytes.extend_from_slice(b"\x00\x00\x00\x00\x00\x00\x00\x00\x00RMSKIN\x00");
        bytes
    }

    #[test]
    fn installs_skins_and_reads_the_manifest() {
        let ini = "[rmskin]\nName=Demo\nLoad=Demo\\Main.ini\n".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        let mut utf16 = vec![0xFF, 0xFE];
        utf16.extend(ini);
        let data = package(&[
            ("RMSKIN.ini", &utf16),
            ("Skins/Demo/Main.ini", b"[Rainmeter]\n"),
            ("Skins/Demo/@Resources/a.png", b"png"),
            ("Plugins/64bit/x.dll", b"dll"),
            ("Skins/../evil.ini", b"x"),
        ]);
        let dir = std::env::temp_dir().join(format!("lumen_pkg_test_{}", std::process::id()));
        let got = extract(std::io::Cursor::new(data), &dir).unwrap();
        let ok = dir.join("Demo").join("Main.ini").is_file() && dir.join("Demo").join("@Resources").join("a.png").is_file();
        let escaped = dir.parent().unwrap().join("evil.ini").exists();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ok, "files missing"); assert!(!escaped, "escaped");
        assert_eq!(got, Installed { name: "Demo".into(), load: Some("Demo\\Main.ini".into()), files: 2, has_plugins: true });
    }

    #[test]
    fn rejects_files_that_are_not_packages() {
        assert!(extract(std::io::Cursor::new(b"hello".to_vec()), Path::new("x")).is_err());
    }
}

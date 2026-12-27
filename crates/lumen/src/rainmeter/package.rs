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

    // Files whose variables the user may have edited; a newer version must not reset them.
    let mut variable_files: Vec<String> = Vec::new();
    let manifest = zip.file_names().find(|n| n.eq_ignore_ascii_case("RMSKIN.ini")).map(str::to_string);
    if let Some(name) = manifest {
        let mut f = zip.by_name(&name).map_err(|e| e.to_string())?;
        // The manifest is UTF-16 in most packages.
        let mut bytes = Vec::new();
        f.read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        let ini = Ini::parse(&decode(&bytes));
        if let Some(s) = ini.section("rmskin") {
            out.name = s.get("Name").unwrap_or_default().trim().to_string();
            out.load = s.get("Load").map(|l| l.trim().replace('/', "\\")).filter(|l| !l.is_empty());
            let listed = s.get("VariableFiles").unwrap_or_default();
            variable_files = listed.split('|').map(|f| f.trim().replace('/', "\\").to_lowercase()).filter(|f| !f.is_empty()).collect();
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
                let keep_values = variable_files.contains(&rest.display().to_string().to_lowercase());
                let dest = skins_root.join(rest);
                if let Some(dir) = dest.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
                }
                let write_error = |e: std::io::Error| format!("cannot write {}: {e}", dest.display());
                if keep_values && dest.is_file() {
                    let mut new = Vec::new();
                    entry.read_to_end(&mut new).map_err(|e| e.to_string())?;
                    let old = std::fs::read(&dest).map_err(|e| format!("cannot read {}: {e}", dest.display()))?;
                    let merged = utf16_file(&keep_variables(&decode(&new), &Ini::parse(&decode(&old))));
                    std::fs::write(&dest, merged).map_err(write_error)?;
                } else {
                    let mut file = std::fs::File::create(&dest).map_err(write_error)?;
                    std::io::copy(&mut entry, &mut file).map_err(write_error)?;
                }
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

/// `new` with the values that `old` has for the same `[Variables]`.
fn keep_variables(new: &str, old: &Ini) -> String {
    let Some(old) = old.section("Variables") else { return new.to_string() };
    let mut inside = false;
    let lines = new.lines().map(|line| {
        let trimmed = line.trim();
        // The same reading of a header as Ini::parse: spaces inside and text after it are fine.
        if let Some((name, _)) = trimmed.strip_prefix('[').and_then(|l| l.split_once(']')) {
            inside = name.trim().eq_ignore_ascii_case("Variables");
        }
        let key = trimmed.split_once('=').map(|(k, _)| k.trim()).filter(|k| inside && !k.starts_with(';') && !k.starts_with('@'));
        match key.and_then(|k| old.get(k).map(|v| (k, v))) {
            Some((k, v)) => format!("{k}={v}\r\n"),
            None => format!("{line}\r\n"),
        }
    });
    lines.collect()
}

fn utf16_file(text: &str) -> Vec<u8> {
    std::iter::once(0xFEFF).chain(text.encode_utf16()).flat_map(u16::to_le_bytes).collect()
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
    fn importing_again_keeps_the_users_variables() {
        let manifest: &[u8] = b"[rmskin]\nName=Demo\nVariableFiles=Demo\\Vars.inc\n";
        let first = package(&[("rmskin.INI", manifest), ("Skins/Demo/Vars.inc", b"[Variables]\nColor=1\nOld=1\n"), ("Skins/Demo/Main.ini", b"[Variables]\nA=1\n")]);
        let second = package(&[("rmskin.INI", manifest), ("Skins/Demo/Vars.inc", b"[Variables]\nColor=2\nNew=2\n[Other]\nColor=3\n"), ("Skins/Demo/Main.ini", b"[Variables]\nA=2\n")]);
        let dir = std::env::temp_dir().join(format!("lumen_pkg_vars_test_{}", std::process::id()));
        extract(std::io::Cursor::new(first), &dir).unwrap();
        std::fs::write(dir.join("Demo").join("Vars.inc"), "[Variables]\nColor=mine\nOld=1\n").unwrap();
        let got = extract(std::io::Cursor::new(second), &dir).unwrap();
        let vars = Ini::load(&dir.join("Demo").join("Vars.inc")).unwrap();
        let main = Ini::load(&dir.join("Demo").join("Main.ini")).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(got.name, "Demo");
        let v = vars.section("Variables").unwrap();
        assert_eq!((v.get("Color"), v.get("New"), v.get("Old")), (Some("mine"), Some("2"), None));
        assert_eq!(vars.section("Other").unwrap().get("Color"), Some("3"));
        assert_eq!(main.section("Variables").unwrap().get("A"), Some("2"));
    }

    #[test]
    fn merging_keeps_ansi_text_and_accepts_loose_headers() {
        // "é" is 0xE9 in the Western code page and not valid UTF-8 on its own.
        let old = Ini::parse(&decode(b"[Variables]\r\nCity=Orl\xE9ans\r\n"));
        let merged = decode(&utf16_file(&keep_variables("[ Variables ] ; mine\nCity=Paris\n", &old)));
        assert!(!merged.contains('\u{FFFD}'), "lost a character: {merged}");
        assert!(merged.contains("City=Orl") && merged.contains("ans\r\n"), "{merged}");
    }

    #[test]
    fn rejects_files_that_are_not_packages() {
        assert!(extract(std::io::Cursor::new(b"hello".to_vec()), Path::new("x")).is_err());
    }
}

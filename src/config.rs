use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
pub fn json(p: impl AsRef<Path>) -> Value {
    fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str(s.trim_start_matches('\u{feff}')).ok())
        .unwrap_or_default()
}
pub fn save(path: &Path, v: Value) -> Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    fs::write(&tmp, serde_json::to_vec_pretty(&v)?)?;
    fs::rename(tmp, path)?;
    Ok(())
}
pub fn valid_address(s: &str) -> bool {
    s.len() == 17
        && s.split(':').count() == 6
        && s.split(':')
            .all(|v| v.len() == 2 && v.bytes().all(|b| b.is_ascii_hexdigit()))
}
#[derive(Clone, Debug, PartialEq)]
pub struct Paths {
    pub dir: PathBuf,
}
impl Paths {
    pub fn load() -> Result<Self> {
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or("找不到 LocalAppData")?)
            .join("WirelessMic");
        fs::create_dir_all(&dir)?;
        Ok(Self { dir })
    }
    pub fn at(&self, file: &str) -> PathBuf {
        self.dir.join(file)
    }
    pub fn selected(&self) -> String {
        json(self.at("selected.json"))["address"]
            .as_str()
            .filter(|s| valid_address(s))
            .unwrap_or_default()
            .to_uppercase()
    }
    pub fn devices(&self) -> Vec<(String, String)> {
        let mut names = std::collections::BTreeMap::new();
        if let Some(map) = json(self.at("names.json")).as_object() {
            for (k, v) in map {
                if valid_address(k)
                    && let Some(s) = v.as_str().filter(|s| !s.trim().is_empty())
                {
                    names.insert(k.to_uppercase(), s.to_string());
                }
            }
        }
        let selected = self.selected();
        if !selected.is_empty() {
            names.entry(selected.clone()).or_insert(selected);
        }
        names.into_iter().collect()
    }
}
#[test]
fn addresses() {
    assert!(valid_address("00:AB:cd:01:ef:99"));
    assert!(!valid_address("00:12:34:56:78:xy"));
    assert!(!valid_address(""));
}

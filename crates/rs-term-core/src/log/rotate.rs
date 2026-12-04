use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn rotate_files(path: &Path, keep: u32) -> Result<(), String> {
    if keep == 0 {
        return Err("rotate keep is 0".into());
    }
    let oldest = numbered(path, keep);
    let parked = numbered(path, keep + 1);
    if oldest.exists() {
        fs::rename(&oldest, &parked).map_err(|error| error.to_string())?;
    }
    for index in (1..=keep).rev() {
        let src = if index == 1 {
            path.to_path_buf()
        } else {
            numbered(path, index - 1)
        };
        let dst = numbered(path, index);
        if src.exists() {
            fs::rename(&src, &dst).map_err(|error| error.to_string())?;
        }
    }
    if parked.exists() {
        let _ = fs::remove_file(&parked);
    }
    Ok(())
}

fn numbered(path: &Path, index: u32) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{index}"));
    PathBuf::from(name)
}

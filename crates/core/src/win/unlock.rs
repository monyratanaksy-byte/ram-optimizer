//! Finds which programs hold a file open, so Windows refuses to delete,
//! move or rename it. Uses the Restart Manager, the same Windows feature
//! installers and PowerToys File Locksmith use.

use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
use windows_sys::Win32::System::RestartManager::{
    RmEndSession, RmGetList, RmRegisterResources, RmStartSession, CCH_RM_SESSION_KEY, RM_PROCESS_INFO,
};

use super::wide;

/// Folders are searched file by file; stop after this many so a huge
/// folder doesn't hang the window.
const MAX_FILES: usize = 5_000;

/// Process IDs holding any of `paths` open. Folders count every file inside.
pub fn locking_pids(paths: &[String]) -> Result<Vec<u32>, String> {
    let mut files = Vec::new();
    for path in paths {
        collect_files(Path::new(path.trim()), &mut files);
    }
    if files.is_empty() {
        return Err("That file or folder doesn't exist".into());
    }

    let mut session = 0u32;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    if unsafe { RmStartSession(&mut session, 0, key.as_mut_ptr()) } != ERROR_SUCCESS {
        return Err("Windows couldn't start the search".into());
    }
    let result = query(session, &files);
    unsafe { RmEndSession(session) };
    result
}

fn query(session: u32, files: &[String]) -> Result<Vec<u32>, String> {
    let wide_files: Vec<Vec<u16>> = files.iter().map(|f| wide(f)).collect();
    let pointers: Vec<*const u16> = wide_files.iter().map(|f| f.as_ptr()).collect();
    let registered = unsafe {
        RmRegisterResources(session, pointers.len() as u32, pointers.as_ptr(), 0, null(), 0, null())
    };
    if registered != ERROR_SUCCESS {
        return Err("Windows couldn't check those files".into());
    }

    let mut infos: Vec<RM_PROCESS_INFO> = Vec::new();
    loop {
        let (mut needed, mut count, mut reasons) = (0u32, infos.len() as u32, 0u32);
        let status = unsafe {
            RmGetList(
                session,
                &mut needed,
                &mut count,
                if infos.is_empty() { null_mut() } else { infos.as_mut_ptr() },
                &mut reasons,
            )
        };
        match status {
            ERROR_SUCCESS => {
                infos.truncate(count as usize);
                let mut pids: Vec<u32> = infos.iter().map(|i| i.Process.dwProcessId).collect();
                pids.sort_unstable();
                pids.dedup();
                return Ok(pids);
            }
            // The list changed size; make room and ask again.
            ERROR_MORE_DATA if needed as usize > infos.len() => {
                infos = vec![unsafe { std::mem::zeroed() }; needed as usize];
            }
            _ => return Err("Windows couldn't list what's using those files".into()),
        }
    }
}

fn collect_files(path: &Path, files: &mut Vec<String>) {
    if files.len() >= MAX_FILES {
        return;
    }
    if path.is_dir() {
        let Ok(entries) = std::fs::read_dir(path) else { return };
        for entry in entries.flatten() {
            collect_files(&entry.path(), files);
        }
    } else if path.exists() {
        files.push(path.to_string_lossy().into_owned());
    }
}

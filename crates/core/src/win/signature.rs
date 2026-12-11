//! Who published an executable, from its digital signature (like Process
//! Explorer's "Verified" column). Checked offline only: no network lookups.

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Security::Cryptography::{CertGetNameStringW, CERT_NAME_SIMPLE_DISPLAY_TYPE};
use windows_sys::Win32::Security::WinTrust::{
    WTHelperGetProvSignerFromChain, WTHelperProvDataFromStateData, WinVerifyTrust, WINTRUST_ACTION_GENERIC_VERIFY_V2,
    WINTRUST_DATA, WINTRUST_FILE_INFO, WTD_CACHE_ONLY_URL_RETRIEVAL, WTD_CHOICE_FILE, WTD_REVOKE_NONE,
    WTD_STATEACTION_CLOSE, WTD_STATEACTION_VERIFY, WTD_UI_NONE,
};

use super::wide;
use crate::Signature;

pub fn check(path: &str) -> Signature {
    // Store apps are signed through the Store's catalog, not inside the exe.
    if path.to_lowercase().contains(r"\windowsapps\") {
        return Signature::Signed("Microsoft Store".into());
    }
    let path = wide(path);
    let mut file = WINTRUST_FILE_INFO {
        cbStruct: size_of::<WINTRUST_FILE_INFO>() as u32,
        pcwszFilePath: path.as_ptr(),
        hFile: null_mut(),
        pgKnownSubject: null_mut(),
    };
    let mut data: WINTRUST_DATA = unsafe { zeroed() };
    data.cbStruct = size_of::<WINTRUST_DATA>() as u32;
    data.dwUIChoice = WTD_UI_NONE;
    data.fdwRevocationChecks = WTD_REVOKE_NONE;
    data.dwUnionChoice = WTD_CHOICE_FILE;
    data.Anonymous.pFile = &mut file;
    data.dwStateAction = WTD_STATEACTION_VERIFY;
    data.dwProvFlags = WTD_CACHE_ONLY_URL_RETRIEVAL;
    let mut action = WINTRUST_ACTION_GENERIC_VERIFY_V2;

    let trusted = unsafe { WinVerifyTrust(null_mut(), &mut action, &mut data as *mut _ as *mut c_void) } == 0;
    let name = if trusted { signer_name(&data) } else { None };

    // Free what the check allocated.
    data.dwStateAction = WTD_STATEACTION_CLOSE;
    unsafe { WinVerifyTrust(null_mut(), &mut action, &mut data as *mut _ as *mut c_void) };

    match (trusted, name) {
        (true, Some(name)) => Signature::Signed(name),
        (true, None) => Signature::Signed("a trusted publisher".into()),
        (false, _) => Signature::Unsigned,
    }
}

/// The name on the signing certificate, e.g. "Google LLC".
fn signer_name(data: &WINTRUST_DATA) -> Option<String> {
    unsafe {
        let provider = WTHelperProvDataFromStateData(data.hWVTStateData);
        if provider.is_null() {
            return None;
        }
        let signer = WTHelperGetProvSignerFromChain(provider, 0, 0, 0);
        if signer.is_null() || (*signer).pasCertChain.is_null() {
            return None;
        }
        let cert = (*(*signer).pasCertChain).pCert;
        if cert.is_null() {
            return None;
        }
        let mut buffer = [0u16; 256];
        let len = CertGetNameStringW(cert, CERT_NAME_SIMPLE_DISPLAY_TYPE, 0, null(), buffer.as_mut_ptr(), buffer.len() as u32);
        // The length includes the terminating zero; 1 means an empty name.
        (len > 1).then(|| String::from_utf16_lossy(&buffer[..len as usize - 1]))
    }
}

//! DPAPI for the local controller identity, scoped to the current Windows user.
use std::io::{self, ErrorKind};
use std::ptr;
use std::slice;

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Cryptography::{
    CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
};
use zeroize::{Zeroize, Zeroizing};

const MAX_SECRET_LEN: usize = 8192;
const MAX_BLOB_LEN: usize = 16384;
const PURPOSE_ENTROPY: &[u8] = b"rook/controller/identity/v1";

struct LocalBlob(CRYPT_INTEGER_BLOB);

impl Drop for LocalBlob {
    fn drop(&mut self) {
        // SAFETY: constructed only after successful DPAPI allocation. We own
        // all cbData bytes exclusively until the matching LocalFree.
        unsafe {
            slice::from_raw_parts_mut(self.0.pbData, self.0.cbData as usize).zeroize();
            LocalFree(self.0.pbData.cast());
        }
    }
}

fn blob_from(data: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { pbData: data.as_ptr().cast_mut(), cbData: data.len() as u32 }
}

fn crypt(input: &[u8], max_in: usize, max_out: usize, protect: bool) -> io::Result<Zeroizing<Vec<u8>>> {
    if input.is_empty() || input.len() > max_in {
        return Err(io::Error::new(ErrorKind::InvalidInput, "invalid DPAPI input size"));
    }
    let input_blob = blob_from(input);
    let entropy_blob = blob_from(PURPOSE_ENTROPY);
    let mut out = CRYPT_INTEGER_BLOB { pbData: ptr::null_mut(), cbData: 0 };
    // SAFETY: DPAPI reads both bounded slices synchronously and initializes
    // the output on success. No UI, description or reserved pointers are used.
    let ok = unsafe {
        if protect {
            CryptProtectData(
                &input_blob,
                ptr::null(),
                &entropy_blob,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        } else {
            CryptUnprotectData(
                &input_blob,
                ptr::null_mut(),
                &entropy_blob,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        }
    };

    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if out.pbData.is_null() {
        return Err(io::Error::other("missing DPAPI buffer"));
    }
    let owned = LocalBlob(out);
    let length = owned.0.cbData as usize;
    if length == 0 || length > max_out {
        return Err(io::Error::other("invalid DPAPI output size"));
    }
    // SAFETY: owned holds the successful allocation until after the copy.
    let bytes = unsafe { slice::from_raw_parts(owned.0.pbData, length) };
    Ok(Zeroizing::new(bytes.to_vec()))
}

pub fn protect(bytes: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    crypt(bytes, MAX_SECRET_LEN, MAX_BLOB_LEN, true)
}
pub fn unprotect(bytes: &[u8]) -> io::Result<Zeroizing<Vec<u8>>> {
    crypt(bytes, MAX_BLOB_LEN, MAX_SECRET_LEN, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn current_user_round_trip_and_bounds() {
        let bytes = vec![17; MAX_SECRET_LEN];
        let protected = protect(&bytes).unwrap();
        assert_ne!(*protected, bytes);
        assert_eq!(*unprotect(&protected).unwrap(), bytes);
        assert!(protect(&[]).is_err());
        assert!(protect(&vec![1; MAX_SECRET_LEN + 1]).is_err());
        assert!(unprotect(&vec![2; MAX_BLOB_LEN + 1]).is_err());
        assert!(unprotect(&protected[..16]).is_err());
    }
}

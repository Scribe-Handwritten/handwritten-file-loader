//! Detecting inserted SD cards (removable drives with media present).

use windows_sys::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};
use windows_sys::Win32::System::Diagnostics::Debug::SetErrorMode;

const DRIVE_REMOVABLE: u32 = 2;
const SEM_FAILCRITICALERRORS: u32 = 0x0001;

#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub letter: char,
    pub label: String,
    pub file_system: String,
    /// Volume serial number; changes when a card is formatted, stable otherwise.
    pub serial: u32,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

impl Card {
    pub fn root(&self) -> String {
        format!("{}:\\", self.letter)
    }

    pub fn describe(&self) -> String {
        let label = if self.label.is_empty() { "No label" } else { &self.label };
        format!(
            "{}: \"{}\" ({}, {:.1} GB, serial {:04X}-{:04X})",
            self.letter,
            label,
            self.file_system,
            self.total_bytes as f64 / 1e9,
            self.serial >> 16,
            self.serial & 0xFFFF
        )
    }
}

/// Stop Windows from popping "There is no disk in the drive" dialogs when a
/// card reader slot is empty.
pub fn suppress_no_disk_dialogs() {
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS);
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

/// All removable drives that currently have a card in them.
pub fn inserted_cards(excluded: &[char]) -> Vec<Card> {
    let mask = unsafe { GetLogicalDrives() };
    let mut out = Vec::new();
    for i in 0..26u32 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i as u8) as char;
        if excluded.contains(&letter) {
            continue;
        }
        let root = wide(&format!("{letter}:\\"));
        if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_REMOVABLE {
            continue;
        }
        let mut label = [0u16; 261];
        let mut fs = [0u16; 261];
        let mut serial = 0u32;
        let mut max_comp = 0u32;
        let mut flags = 0u32;
        let ok = unsafe {
            GetVolumeInformationW(
                root.as_ptr(),
                label.as_mut_ptr(),
                label.len() as u32,
                &mut serial,
                &mut max_comp,
                &mut flags,
                fs.as_mut_ptr(),
                fs.len() as u32,
            )
        };
        if ok == 0 {
            // Empty card-reader slot.
            continue;
        }
        let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
        unsafe {
            GetDiskFreeSpaceExW(root.as_ptr(), &mut free, &mut total, &mut total_free);
        }
        out.push(Card {
            letter,
            label: from_wide(&label),
            file_system: from_wide(&fs),
            serial,
            total_bytes: total,
            free_bytes: free,
        });
    }
    out
}

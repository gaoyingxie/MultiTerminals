//! Embeds `packaging/icons/icon.ico` as Win32 `RT_GROUP_ICON` (ID 1) / `RT_ICON` resources
//! into `multiterminals.exe` using pure Rust std (no external build crates or
//! `rc.exe` PATH lookup required, so `--locked --offline` builds always succeed).

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const RT_ICON: u16 = 3;
const RT_GROUP_ICON: u16 = 14;
const APP_ICON_GROUP_ID: u16 = 1;
const LANG_EN_US: u16 = 0x0409;
const MEM_ICON: u16 = 0x1010; // MOVEABLE | DISCARDABLE
const MEM_GROUP_ICON: u16 = 0x1030; // MOVEABLE | PURE | DISCARDABLE

fn main() {
    println!("cargo:rerun-if-changed=packaging/icons/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(
        env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|e| panic!("CARGO_MANIFEST_DIR missing: {e}")),
    );
    let out_dir = PathBuf::from(
        env::var("OUT_DIR").unwrap_or_else(|e| panic!("OUT_DIR missing: {e}")),
    );

    let ico_path = manifest_dir.join("packaging").join("icons").join("icon.ico");
    let ico = fs::read(&ico_path)
        .unwrap_or_else(|e| panic!("failed to read {}: {e}", ico_path.display()));
    let res = build_icon_res(&ico)
        .unwrap_or_else(|e| panic!("invalid {}: {e}", ico_path.display()));

    let res_path = out_dir.join("app_icon.res");
    fs::write(&res_path, &res)
        .unwrap_or_else(|e| panic!("failed to write {}: {e}", res_path.display()));

    link_resource(&res_path, &out_dir);
}

fn link_resource(res_path: &Path, out_dir: &Path) {
    match env::var("CARGO_CFG_TARGET_ENV").as_deref() {
        Ok("gnu") => {
            let obj_path = out_dir.join("app_icon.o");
            let status = Command::new("windres")
                .args(["-i", &res_path.to_string_lossy(), "-o", &obj_path.to_string_lossy()])
                .status()
                .unwrap_or_else(|e| panic!("failed to invoke windres: {e}"));
            assert!(status.success(), "windres exited with {status}");
            println!("cargo:rustc-link-arg-bin=multiterminals={}", obj_path.display());
        }
        _ => {
            // MSVC link.exe and lld-link natively accept binary .res inputs.
            println!("cargo:rustc-link-arg-bin=multiterminals={}", res_path.display());
        }
    }
}

fn build_icon_res(ico: &[u8]) -> Result<Vec<u8>, String> {
    if ico.len() < 6 {
        return Err("file shorter than 6-byte ICONDIR header".into());
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let ico_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]);
    if reserved != 0 || ico_type != 1 || count == 0 {
        return Err(format!(
            "unexpected ICONDIR header (reserved={reserved}, type={ico_type}, count={count})"
        ));
    }

    let dir_end = 6usize
        .checked_add(usize::from(count) * 16)
        .ok_or_else(|| "ICONDIR directory size overflow".to_string())?;
    if ico.len() < dir_end {
        return Err("file truncated inside ICONDIRENTRY table".into());
    }

    let mut res = Vec::with_capacity(ico.len() + usize::from(count) * 40 + 128);
    // Standard 32-byte Win32 .res signature header (type=0, name=0, data=empty).
    push_res_record(&mut res, 0, 0, 0, 0, &[]);

    let mut group_data = Vec::with_capacity(6 + usize::from(count) * 14);
    group_data.extend_from_slice(&0u16.to_le_bytes());
    group_data.extend_from_slice(&1u16.to_le_bytes());
    group_data.extend_from_slice(&count.to_le_bytes());

    for idx in 0..usize::from(count) {
        let entry_off = 6 + idx * 16;
        let bytes_in_res = u32::from_le_bytes([
            ico[entry_off + 8],
            ico[entry_off + 9],
            ico[entry_off + 10],
            ico[entry_off + 11],
        ]) as usize;
        let image_off = u32::from_le_bytes([
            ico[entry_off + 12],
            ico[entry_off + 13],
            ico[entry_off + 14],
            ico[entry_off + 15],
        ]) as usize;
        let image_end = image_off
            .checked_add(bytes_in_res)
            .ok_or_else(|| format!("icon frame {idx} offset overflow"))?;
        if bytes_in_res == 0 || image_end > ico.len() {
            return Err(format!(
                "icon frame {idx} out of bounds (offset={image_off}, size={bytes_in_res}, len={})",
                ico.len()
            ));
        }

        let icon_id = (idx + 1) as u16;
        push_res_record(&mut res, RT_ICON, icon_id, MEM_ICON, LANG_EN_US, &ico[image_off..image_end]);

        // GRPICONDIRENTRY: first 12 bytes of ICONDIRENTRY + 2-byte resource ID.
        group_data.extend_from_slice(&ico[entry_off..entry_off + 12]);
        group_data.extend_from_slice(&icon_id.to_le_bytes());
    }

    push_res_record(
        &mut res,
        RT_GROUP_ICON,
        APP_ICON_GROUP_ID,
        MEM_GROUP_ICON,
        LANG_EN_US,
        &group_data,
    );
    Ok(res)
}

fn push_res_record(
    out: &mut Vec<u8>,
    res_type: u16,
    res_id: u16,
    mem_flags: u16,
    lang_id: u16,
    data: &[u8],
) {
    out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    out.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
    out.extend_from_slice(&0xFFFFu16.to_le_bytes()); // Type ordinal marker
    out.extend_from_slice(&res_type.to_le_bytes()); // Type ID
    out.extend_from_slice(&0xFFFFu16.to_le_bytes()); // Name ordinal marker
    out.extend_from_slice(&res_id.to_le_bytes()); // Name ID
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&mem_flags.to_le_bytes()); // MemoryFlags
    out.extend_from_slice(&lang_id.to_le_bytes()); // LanguageId
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

//! Offline verification of the Blue/Black Pill Superloop pilot package.
use crate::core::boards::BoardId;
use p256::ecdsa::{signature::Verifier, Signature, VerifyingKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

const FLASH_BASE: u32 = 0x0800_0000;
pub fn target_id(board: BoardId) -> &'static str {
    match board {
        BoardId::BluePill => "stm32f103c8t6",
        BoardId::BlackPill => "stm32f411ceu6",
    }
}

// These are consistency checks for the two *stock* Superloop linker scripts,
// not a hardware identity check. The smaller F103 stack also fits into F411 RAM.
fn validate_payload(board: BoardId, image: &[u8], version: &str) -> Result<(), String> {
    let (ram, len) = board.profile().ram;
    let vectors = image.get(..8).ok_or("missing reset vectors")?;
    let sp = u32::from_le_bytes(vectors[..4].try_into().unwrap());
    let reset = u32::from_le_bytes(vectors[4..].try_into().unwrap());
    let pc = reset & !1;
    if sp != ram + len || reset & 1 == 0 || pc < FLASH_BASE + 8 || pc > FLASH_BASE + image.len() as u32 - 2 {
        return Err("reset vectors do not match selected target or signed extent".into());
    }
    // Same exact Superloop version format as the packager, including __DATE__/__TIME__.
    // Count *all* banners, including conflicting versions. Parse from the short suffix.
    let mut banners = image.windows(11).enumerate().filter_map(|(i, s)| {
        if s != b" superloop\0" || i < 21 { return None; }
        let start = i - 21;
        let stamp = &image[start..i];
        let pattern = b" Aaa dd dddd dd:dd:dd";
        if !stamp.iter().zip(pattern).enumerate().all(|(j, (&v, &p))| match p {
            b'A' => v.is_ascii_uppercase(),
            b'a' => v.is_ascii_lowercase(),
            b'd' => v.is_ascii_digit() || (j == 5 && v == b' '),
            _ => v == p,
        }) { return None; }
        let prefix = &image[..start];
        let name = &prefix[prefix.iter().rposition(|b| !(0x20..=0x7e).contains(b)).map_or(0, |j| j+1)..];
        if name.is_empty() || name.len() > 80 || !name[0].is_ascii_alphanumeric()
            || !name.iter().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(b)) { return None; }
        Some(name)
    });
    if banners.next() != Some(version.as_bytes()) || banners.next().is_some() {
        return Err("signed version does not match a unique Superloop banner".into());
    }
    Ok(())
}

const MANIFEST_MAX: usize = 4096;
const PACKAGE_FILES: [&str; 3] = ["firmware.bin", "manifest.json", "manifest.sig"];

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u32,
    target: String,
    variant: String,
    version: String,
    git_commit: String,
    security_counter: u32,
    key_id: String,
    flash_base: u32,
    flash_size: u32,
    image_size: u32,
    image_sha256: String,
}

fn read_file(path: &Path, max: usize) -> Result<Vec<u8>, String> {
    let stat = fs::symlink_metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !stat.is_file() || stat.len() > max as u64 {
        return Err(format!("not a regular file of at most {max} bytes: {}", path.display()));
    }
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?
        .take((max + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if bytes.len() > max {
        return Err(format!("file exceeds size limit: {}", path.display()));
    }
    Ok(bytes)
}

fn hex_sha256(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

fn fixed_hex(s: &str, len: usize) -> bool {
    s.len() == len && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Private bytes can only be constructed after signature and image verification.
pub struct VerifiedPackage {
    manifest: Manifest,
    image: Box<[u8]>,
    evidence: [u8; 32],
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Target {
    pub board: Option<BoardId>,
    pub primgpt: bool,
    pub superloop: bool,
}

impl Target {
    pub fn compatible(self) -> bool {
        self.board.is_some() && self.primgpt && self.superloop
    }
}

/// Read-only plan. No hardware/writer API accepts it in this pilot.
pub struct Prepared<'a> {
    image: &'a [u8],
    base: u32,
}

impl Prepared<'_> {
    pub fn extent(&self) -> (u32, usize) {
        (self.base, self.image.len())
    }

    #[cfg(test)] // No live SWD transport is wired to this pilot.
    fn compare_readback(&self, read: impl FnOnce(u32, usize) -> Result<Vec<u8>, String>) -> Result<(), String> {
        let actual = read(self.base, self.image.len())?;
        if actual.len() != self.image.len() {
            return Err("readback length does not match the signed image".into());
        }
        if let Some(i) = actual.iter().zip(self.image).position(|(a, b)| a != b) {
            return Err(format!("readback mismatch at 0x{:08x}", self.base + i as u32));
        }
        Ok(())
    }
}

impl VerifiedPackage {
    pub fn target(&self) -> &str {
        &self.manifest.target
    }

    pub fn matches(&self, target: Target) -> bool {
        target.compatible() && target.board.map(target_id) == Some(self.target())
    }

    pub fn version(&self) -> &str {
        &self.manifest.version
    }

    pub fn image_sha256(&self) -> &str {
        &self.manifest.image_sha256
    }

    pub fn same_artifact(&self, fresh: &Self) -> bool {
        self.evidence == fresh.evidence && self.image == fresh.image
    }

    /// The plan uses only immutable owned bytes from the verified package.
    /// The caller must re-read and verify selected inputs before planning.
    pub fn prepare<'a>(&'a self, fresh: &Self, target: Target) -> Result<Prepared<'a>, &'static str> {
        if !self.matches(target) {
            return Err("Пакет не соответствует выбранной плате, профилю или варианту.");
        }
        if !self.same_artifact(fresh) {
            return Err("Пакет или ключ изменились. Нужна повторная проверка.");
        }
        Ok(Prepared { image: &self.image, base: self.manifest.flash_base })
    }
}

pub fn verify_package(package: &Path, trusted_key: &Path, board: BoardId) -> Result<VerifiedPackage, String> {
    let canonical_pkg = package.canonicalize().map_err(|e| format!("package: {e}"))?;
    let canonical_key = trusted_key.canonicalize().map_err(|e| format!("trusted key: {e}"))?;
    if canonical_key.starts_with(&canonical_pkg) {
        return Err("trusted key must come from outside the package directory".into());
    }
    let mut count = 0;
    for e in fs::read_dir(&canonical_pkg).map_err(|e| format!("package: {e}"))? {
        let name = e.map_err(|e| format!("package: {e}"))?.file_name();
        if !PACKAGE_FILES.iter().any(|&expected| name == expected) {
            return Err("unexpected package entry (exactly three files are required)".into());
        }
        count += 1;
    }
    if count != PACKAGE_FILES.len() {
        return Err("missing package files".into());
    }

    let key = read_file(&canonical_key, 65)?;
    if key.len() != 65 || key[0] != 0x04 {
        return Err("trusted key must be a 65-byte uncompressed SEC1 P-256 point".into());
    }
    let public = VerifyingKey::from_sec1_bytes(&key).map_err(|_| "invalid trusted P-256 key")?;
    let manifest_bytes = read_file(&canonical_pkg.join("manifest.json"), MANIFEST_MAX)?;
    let sig_bytes = read_file(&canonical_pkg.join("manifest.sig"), 64)?;
    let signature = Signature::from_slice(&sig_bytes).map_err(|_| "expected valid raw P-256 r||s signature (64 bytes)")?;
    public.verify(&manifest_bytes, &signature).map_err(|_| "manifest signature invalid for trusted key")?;
    let m: Manifest = serde_json::from_slice(&manifest_bytes).map_err(|e| format!("manifest format: {e}"))?;
    if m.schema != 1 || m.target != target_id(board) || m.variant != "superloop" {
        return Err(format!("unsupported schema, target or firmware variant: expected {} Superloop", target_id(board)));
    }
    if m.key_id != hex_sha256(&key) {
        return Err("signed key_id does not match the trusted key".into());
    }
    if !fixed_hex(&m.git_commit, 40)
        || !fixed_hex(&m.image_sha256, 64)
        || m.version.is_empty()
        || m.version.len() > 80
        || !m.version.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-".contains(&b))
    {
        return Err("invalid version, Git commit or image SHA-256".into());
    }
    let (base, capacity) = board.profile().flash;
    if m.flash_base != base || m.flash_size != capacity || !(8..=capacity).contains(&m.image_size) {
        let model = match board { BoardId::BluePill => "F103C8", BoardId::BlackPill => "F411CE" };
        return Err(format!("invalid {model} flash address, length or capacity"));
    }
    let image = read_file(&canonical_pkg.join("firmware.bin"), m.image_size as usize)?;
    if image.len() != m.image_size as usize || hex_sha256(&image) != m.image_sha256 {
        return Err("firmware image length or SHA-256 differs from signed manifest".into());
    }
    validate_payload(board, &image, &m.version)?;
    let mut context = Sha256::new();
    context.update(&key);
    context.update(&sig_bytes);
    context.update(&manifest_bytes);
    Ok(VerifiedPackage { manifest: m, image: image.into_boxed_slice(), evidence: context.finalize().into() })
}

/// Handle the pilot command before touching the GUI, any settings, or ports.
pub fn dispatch(args: impl IntoIterator<Item = std::ffi::OsString>) -> Option<i32> {
    let mut args = args.into_iter();
    if args.next()? != "--verify-fw-package" {
        return None;
    }
    let result = (|| {
        let package = PathBuf::from(args.next().ok_or("missing package directory")?);
        if args.next().as_deref() != Some(std::ffi::OsStr::new("--trusted-key")) {
            return Err("expected --trusted-key (public SEC1 from a trusted source independent of package)".into());
        }
        let key = PathBuf::from(args.next().ok_or("missing trusted public key path")?);
        // Legacy Blue CLI stays valid. Never pick the expected board from the package.
        let board = match args.next() {
            None => BoardId::BluePill,
            Some(flag) if flag == "--target" => {
                let name = args.next().ok_or("missing --target value")?;
                BoardId::ALL.into_iter().find(|&b| name == target_id(b)).ok_or("unsupported --target")?
            }
            _ => return Err("expected --target stm32f103c8t6 or --target stm32f411ceu6".into()),
        };
        if args.next().is_some() {
            return Err("unexpected extra arguments".into());
        }
        let package_dir = package;
        let package = verify_package(&package_dir, &key, board)?;
        let fresh = verify_package(&package_dir, &key, board)?;
        package.prepare(&fresh, Target { board: Some(board), primgpt: true, superloop: true })?;
        Ok::<_, String>(package)
    })();
    match result {
        Ok(package) => {
            let m = package.manifest;
            println!("Package signature: valid; firmware.bin: matches signed SHA-256");
            println!("{} {} {} (commit {}, declared counter {})", m.target, m.variant, m.version, m.git_commit, m.security_counter);
            println!("Dry-run scope: image 0x{:08x} + {} bytes; Flash/device/rollback NOT checked; no write attempted.",
                m.flash_base, m.image_size);
            Some(0)
        }
        Err(e) => {
            eprintln!("Unverified package: {e}");
            Some(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const TARGET: Target = Target { board: Some(BoardId::BluePill), primgpt: true, superloop: true };

    #[test]
    fn both_boards_enforce_vectors_range_and_superloop_version() {
        for board in BoardId::ALL {
            let (ram, len) = board.profile().ram;
            let mut image = (ram + len).to_le_bytes().to_vec();
            image.extend_from_slice(&(FLASH_BASE + 9).to_le_bytes());
            image.extend_from_slice(b"\x00\x00v1.2 Dec  1 2026 10:11:12 superloop\0");
            assert!(validate_payload(board, &image, "v1.2").is_ok());
            assert!(validate_payload(board, &image, "v1.3").is_err());
            let other = if board == BoardId::BluePill { BoardId::BlackPill } else { BoardId::BluePill };
            assert!(validate_payload(other, &image, "v1.2").is_err());
            let mut duplicate = image.clone();
            duplicate.extend_from_slice(&image[8..]);
            assert!(validate_payload(board, &duplicate, "v1.2").is_err());
            image[4] = 8;
            assert!(validate_payload(board, &image, "v1.2").is_err());
            image[4] = 101;
            assert!(validate_payload(board, &image, "v1.2").is_err());
        }
    }

    fn fake_verified(evidence: u8) -> VerifiedPackage {
        VerifiedPackage {
            manifest: Manifest {
                schema: 1, target: "stm32f103c8t6".into(), variant: "superloop".into(),
                version: "mock-only".into(), git_commit: "0".repeat(40), security_counter: 0,
                key_id: "0".repeat(64), flash_base: FLASH_BASE, flash_size: 65536,
                image_size: 8, image_sha256: "0".repeat(64),
            },
            image: vec![1, 2, 3, 4, 5, 6, 7, 8].into_boxed_slice(),
            evidence: [evidence; 32],
        }
    }

    #[test]
    fn preflight_requires_matching_immutable_inputs_and_current_target() {
        let v = fake_verified(1);
        let replacement = fake_verified(2);
        assert!(v.prepare(&replacement, TARGET).is_err());
        for incompatible in [
            Target { board: Some(BoardId::BlackPill), ..TARGET },
            Target { primgpt: false, ..TARGET },
            Target { superloop: false, ..TARGET },
        ] {
            assert!(v.prepare(&v, incompatible).is_err());
        }
        assert_eq!(v.prepare(&v, TARGET).unwrap().extent(), (FLASH_BASE, 8));
    }

    #[test]
    fn mock_swd_reads_exact_signed_range_and_rejects_disconnect_length_and_mismatch() {
        let v = fake_verified(1);
        let plan = v.prepare(&v, TARGET).unwrap();
        assert_eq!(plan.compare_readback(|a, n| {
            assert_eq!((a, n), (FLASH_BASE, 8));
            Ok((1..=8).collect())
        }), Ok(()));
        assert_eq!(plan.compare_readback(|_, _| Err("disconnected".into())), Err("disconnected".into()));
        assert!(plan.compare_readback(|_, _| Ok(vec![1; 7])).unwrap_err().contains("length"));
        assert!(plan.compare_readback(|_, _| Ok(vec![1, 2, 3, 0, 5, 6, 7, 8]))
            .unwrap_err().contains("0x08000003"));
    }

    #[test]
    fn manifest_rejects_extra_and_duplicate_fields() {
        let manifest = r#"{"schema":1,"target":"stm32f103c8t6","variant":"superloop","version":"x","git_commit":"aa","security_counter":0,"key_id":"aa","flash_base":134217728,"flash_size":65536,"image_size":8,"image_sha256":"aa"}"#;
        assert!(serde_json::from_str::<Manifest>(manifest).is_ok());
        for field in [r#""schema":1,"#, r#""extra":false,"#] {
            assert!(serde_json::from_str::<Manifest>(&format!("{{{field}{}", &manifest[1..])).is_err());
        }
    }
}

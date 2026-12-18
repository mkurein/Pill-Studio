//! Подписанные пакеты Superloop для Blue Pill и Black Pill: цели, CLI и план записи.
//! Сама проверка — общий модуль [`crate::fwtrust`] (тот же, что в H7 Studio).
use crate::core::boards::BoardId;
use crate::fwtrust::{self, Payload, Spec, VerifiedPackage};
use std::path::PathBuf;

pub const BLUE: Spec = Spec {
    id: "stm32f103c8t6",
    model: "F103C8",
    board: "Blue Pill",
    flash_base: 0x0800_0000,
    flash_size: 64 * 1024,
    variants: &["superloop"],
    payload: Payload::Superloop { stack_top: 0x2000_5000 },
};

pub const BLACK: Spec = Spec {
    id: "stm32f411ceu6",
    model: "F411CE",
    board: "Black Pill",
    flash_base: 0x0800_0000,
    flash_size: 512 * 1024,
    variants: &["superloop"],
    payload: Payload::Superloop { stack_top: 0x2002_0000 },
};

pub fn spec(board: BoardId) -> &'static Spec {
    match board {
        BoardId::BluePill => &BLUE,
        BoardId::BlackPill => &BLACK,
    }
}

pub fn target_id(board: BoardId) -> &'static str {
    spec(board).id
}

/// Что выбрано в «Обзоре». Пакет подходит только к своей плате, проекту primGPT и варианту «Суперцикл».
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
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

pub fn verify(package: &std::path::Path, key: &std::path::Path, board: BoardId) -> Result<VerifiedPackage, fwtrust::Failure> {
    fwtrust::verify_package(package, key, spec(board), Some("superloop"))
}

pub fn matches(v: &VerifiedPackage, target: Target) -> bool {
    target.compatible() && target.board.map(target_id) == Some(v.target())
}

/// План записи: только неизменяемые байты проверенного пакета. Перед планом вызывающий
/// заново читает и проверяет выбранные файлы (`fresh`), чтобы их не подменили после проверки.
pub fn prepare(v: &VerifiedPackage, fresh: &VerifiedPackage, target: Target) -> Result<(u32, std::sync::Arc<[u8]>), &'static str> {
    if !matches(v, target) {
        return Err("Пакет не соответствует выбранной плате, профилю или варианту.");
    }
    if !v.same_artifact(fresh) {
        return Err("Пакет или ключ изменились. Нужна повторная проверка.");
    }
    Ok((v.base(), v.image()))
}

/// Команда CLI до запуска GUI, настроек и портов.
pub fn dispatch(args: impl IntoIterator<Item = std::ffi::OsString>) -> Option<i32> {
    let mut args = args.into_iter();
    if args.next()? != "--verify-fw-package" {
        return None;
    }
    let result = (|| {
        let package = PathBuf::from(args.next().ok_or("missing package directory")?);
        if args.next().as_deref() != Some(std::ffi::OsStr::new("--trusted-key")) {
            return Err("expected --trusted-key (public SEC1 from a trusted source independent of package)".to_string());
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
        Ok((package, key, board))
    })();
    let (package_dir, key, board) = match result {
        Ok(x) => x,
        Err(e) => {
            eprintln!("Unverified package: {e}");
            return Some(1);
        }
    };
    let checked = verify(&package_dir, &key, board).and_then(|v| {
        let fresh = verify(&package_dir, &key, board)?;
        prepare(&v, &fresh, Target { board: Some(board), primgpt: true, superloop: true }).map_err(|e| fwtrust::Failure {
            step: fwtrust::Step::Image,
            verdict: fwtrust::Verdict::Faulty,
            detail: e.into(),
            ru: e.into(),
        })?;
        Ok(v)
    });
    match checked {
        Ok(v) => {
            let m = v.manifest();
            println!("Verdict: {}", fwtrust::Verdict::Genuine.code());
            println!("Package signature: valid; firmware.bin: matches signed SHA-256");
            println!(
                "{} {} {} (commit {}, declared counter {})",
                m.target, m.variant, m.version, m.git_commit, m.security_counter
            );
            println!(
                "Dry-run scope: image 0x{:08x} + {} bytes; Flash/device/rollback NOT checked; no write attempted.",
                m.flash_base, m.image_size
            );
            Some(0)
        }
        Err(f) => {
            eprintln!("Verdict: {} (step: {:?})", f.verdict.code(), f.step);
            eprintln!("Unverified package: {}", f.detail);
            eprintln!("{}", f.ru);
            Some(1)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn specs_follow_board_profiles() {
        for board in BoardId::ALL {
            let p = board.profile();
            let s = spec(board);
            assert_eq!((s.flash_base, s.flash_size), p.flash);
            assert_eq!(s.payload, Payload::Superloop { stack_top: p.ram.0 + p.ram.1 });
        }
    }

    #[test]
    fn target_needs_board_primgpt_and_superloop() {
        let t = Target { board: Some(BoardId::BluePill), primgpt: true, superloop: true };
        assert!(t.compatible());
        assert!(!Target { superloop: false, ..t }.compatible());
        assert!(!Target { primgpt: false, ..t }.compatible());
        assert!(!Target { board: None, ..t }.compatible());
    }
}

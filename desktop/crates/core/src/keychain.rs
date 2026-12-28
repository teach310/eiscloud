//! キーチェーン。触るのは、下の名前の試験用の1件だけ。

#[cfg(target_os = "macos")]
mod mac {
    use security_framework::base::Error;
    use security_framework::os::macos::keychain::SecKeychain;
    use security_framework::passwords::{
        PasswordOptions, delete_generic_password, generic_password, get_generic_password, set_generic_password,
        set_generic_password_options,
    };

    const SERVICE: &str = "dev.eisdrive.trial";
    const ACCOUNT: &str = "trial-only";
    pub const VALUE: &str = "eisdrive-trial-dummy-value";

    fn told<T>(result: Result<T, Error>, ok: impl FnOnce(T) -> String) -> String {
        match result {
            Ok(v) => ok(v),
            Err(e) => format!("失敗 {}", e.code()),
        }
    }

    fn same(value: Vec<u8>) -> String {
        if value == VALUE.as_bytes() { "読めた（同じ値）".into() } else { "読めたが、値が違う".into() }
    }

    /// `ask` が偽なら、許可の窓が要る場面で窓を出さずに失敗させる（-25308）
    pub fn run(what: &str, ask: bool) -> String {
        let _quiet = if ask { None } else { SecKeychain::disable_user_interaction().ok() };
        if !ask && _quiet.is_none() {
            return "窓を止められなかったので、しない".into();
        }
        match what {
            "set" => told(set_generic_password(SERVICE, ACCOUNT, VALUE.as_bytes()), |()| "書けた".into()),
            "get" => told(get_generic_password(SERVICE, ACCOUNT), same),
            "delete" => told(delete_generic_password(SERVICE, ACCOUNT), |()| "消した".into()),
            // 新しいほうの保管場所（データ保護キーチェーン）。Apple の登録がある署名が要るはず
            "set-new" => {
                let mut options = PasswordOptions::new_generic_password(SERVICE, "trial-only-new");
                options.use_protected_keychain();
                told(set_generic_password_options(VALUE.as_bytes(), options), |()| "書けた".into())
            }
            "get-new" => {
                let mut options = PasswordOptions::new_generic_password(SERVICE, "trial-only-new");
                options.use_protected_keychain();
                told(generic_password(options), same)
            }
            _ => "set | get | delete | set-new | get-new".into(),
        }
    }
}

#[cfg(target_os = "macos")]
pub use mac::run;

#[cfg(not(target_os = "macos"))]
pub fn run(_: &str, _: bool) -> String {
    "この試作は macOS だけ".into()
}

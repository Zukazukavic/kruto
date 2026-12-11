use std::ffi::OsString;

// Each caller initializes its setting inside a OnceLock, so a deprecated name
// produces one warning even when the setting is queried on the hot path.
pub(crate) fn setting(suffix: &str) -> Option<OsString> {
    lookup(
        suffix,
        |key| std::env::var_os(key),
        |old, new| {
            tracing::warn!("{old} is deprecated; use {new}");
        },
    )
}

fn lookup(
    suffix: &str,
    get: impl Fn(&str) -> Option<OsString>,
    warn: impl FnOnce(&str, &str),
) -> Option<OsString> {
    let new = format!("NATIV64_{suffix}");
    get(&new).or_else(|| {
        let old = format!("NATIV64_VICTORY_{suffix}");
        get(&old).inspect(|_| warn(&old, &new))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefer_new_even_if_empty_and_warn_only_on_fallback() {
        let new = "NATIV64_ALIAS_SPLIT";
        let old = "NATIV64_VICTORY_ALIAS_SPLIT";
        assert_eq!(
            lookup(
                "ALIAS_SPLIT",
                |k| Some(if k == new { "" } else { "1" }.into()),
                |_, _| panic!()
            ),
            Some("".into())
        );
        let mut warned = false;
        assert_eq!(
            lookup(
                "ALIAS_SPLIT",
                |k| (k == old).then(|| "1".into()),
                |a, b| {
                    assert_eq!((a, b), (old, new));
                    warned = true;
                }
            ),
            Some("1".into())
        );
        assert!(warned);
        assert!(lookup("ALIAS_SPLIT", |_| None, |_, _| panic!()).is_none());
    }
}

//! Admin-facing error formatting helpers.

/// `Display` only renders the reason and detail; the actual cause (`ENOSPC`,
/// `EACCES`, a read-only mount) lives in the source chain. Admin responses and
/// daemon logs must include it, otherwise operators only see
/// `set origin URL failed` and look in the wrong direction.
pub fn error_detail(err: &wp_error::RunError) -> String {
    let mut message = err.to_string();
    for source in err.source_chain() {
        message.push_str("\n  -> Source: ");
        message.push_str(&source);
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;
    use orion_error::conversion::ToStructError;
    use wp_error::run_error::RunReason;

    #[test]
    fn includes_source_chain() {
        let err = RunReason::core_conf()
            .to_err()
            .with_detail("set origin URL failed")
            .with_source(std::io::Error::from_raw_os_error(28));
        let detail = error_detail(&err);
        assert!(detail.contains("set origin URL failed"), "{detail}");
        assert!(
            detail.contains("No space left on device") || detail.contains("StorageFull"),
            "source chain missing from {detail:?}"
        );
    }

    #[test]
    fn without_source_matches_display() {
        let err = RunReason::core_conf()
            .to_err()
            .with_detail("nothing to update");
        let detail = error_detail(&err);
        assert_eq!(detail, err.to_string());
        assert!(!detail.contains("-> Source:"), "{detail}");
    }

    /// An error whose own `source()` points at another error: both frames must be
    /// rendered, outermost first.
    #[derive(Debug)]
    struct WrappedIo {
        context: &'static str,
        inner: std::io::Error,
    }

    impl std::fmt::Display for WrappedIo {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(f, "{}", self.context)
        }
    }

    impl std::error::Error for WrappedIo {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(&self.inner)
        }
    }

    #[test]
    fn walks_nested_sources_in_order() {
        let err = RunReason::core_conf()
            .to_err()
            .with_detail("set origin URL failed")
            .with_source(WrappedIo {
                context: "failed to write config file",
                inner: std::io::Error::from_raw_os_error(28),
            });
        let detail = error_detail(&err);
        assert_eq!(detail.matches("-> Source: ").count(), 2, "{detail}");
        let outer = detail
            .find("failed to write config file")
            .expect("outer source frame missing");
        let inner = detail
            .find("No space left on device")
            .or_else(|| detail.find("StorageFull"))
            .expect("inner source frame missing");
        assert!(outer < inner, "outer cause must come first: {detail}");
    }
}

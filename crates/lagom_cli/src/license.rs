// Copyright (c) 2026 Srihan Yeleswarapu.
// Licensed under the Apache License, Version 2.0 (LICENSE.md).

//! `lagom license`: print the embedded license text.

use super::args::CliResult;

const LICENSE_TEXT: &str = include_str!("../../../LICENSE.md");

pub fn cmd_license() -> CliResult {
    print!("{LICENSE_TEXT}");
    Ok(())
}

#[cfg(test)]
mod coverage_tests {
    use super::*;

    #[test]
    fn embedded_license_is_the_apache_text_with_the_copyright_notice() {
        assert!(LICENSE_TEXT.contains("Apache License"), "{LICENSE_TEXT}");
        assert!(LICENSE_TEXT.contains("Version 2.0"), "{LICENSE_TEXT}");
        assert!(
            LICENSE_TEXT.contains("Copyright (c) 2026 Srihan Yeleswarapu"),
            "{LICENSE_TEXT}"
        );
        let on_disk = include_str!("../../../LICENSE.md");
        assert_eq!(LICENSE_TEXT, on_disk, "the binary embeds the repo's LICENSE.md verbatim");
    }

    #[test]
    fn cmd_license_succeeds() {
        assert!(cmd_license().is_ok());
    }
}

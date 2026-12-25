//! Embedded license, warranty notice, source-code provenance, and third-party attributions.
//!
//! Embedding the full GNU GPL v3.0 text and third-party notices inside the binary enables
//! standalone `.exe` distribution while satisfying GPL-3.0-only notice requirements.

pub const APP_NAME: &str = "Amp-rs";
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const APP_LICENSE_ID: &str = env!("CARGO_PKG_LICENSE");
pub const APP_REPOSITORY: &str = env!("CARGO_PKG_REPOSITORY");
pub const APP_DESCRIPTION: &str = env!("CARGO_PKG_DESCRIPTION");

/// Full GNU General Public License v3.0 text bundled from the repository root `LICENSE`.
pub const GPL_V3_TEXT: &str = include_str!("../LICENSE");

/// Short copyright, license, and no-warranty notice (GPL-3.0 Section 5 / 15 / 16).
pub const LICENSE_NOTICE: &str = "\
Amp-rs — Low-latency Pure Rust standalone guitar amp simulator for Windows (ASIO / WASAPI)
Licensed under the GNU General Public License v3.0 (GPL-3.0-only).

This program is free software: you can redistribute it and/or modify it under the terms
of the GNU General Public License version 3 as published by the Free Software Foundation.

This program is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY;
without even the implied warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.
See the GNU General Public License for more details.";

/// Third-party trademarks and direct open-source dependency notices.
pub const THIRD_PARTY_NOTICES: &str = "\
- Steinberg ASIO SDK: ASIO is a trademark and software of Steinberg Media Technologies GmbH.
  This application links against the Steinberg ASIO SDK under the terms of the
  GNU General Public License Version 3 (GPLv3).
- NeuralAmpModeler-rs: Apache-2.0
- cpal: Apache-2.0
- eframe / egui: MIT OR Apache-2.0
- wry / tao: MIT OR Apache-2.0
- rfd: MIT
- ringbuf: MIT OR Apache-2.0
- rustfft: MIT OR Apache-2.0
- serde / serde_json: MIT OR Apache-2.0
- anyhow / atomic_float / tracing / tracing-subscriber: MIT OR Apache-2.0
- alphaTab 1.9.0 (bundled, unmodified): MPL-2.0, (c) Daniel Kuschny and Contributors
  Source code: https://github.com/CoderLine/alphaTab
- Bravura music font (bundled): SIL OFL 1.1, (c) Steinberg Media Technologies GmbH
- Sonivox soundfont (bundled): Apache-2.0, (c) Sonic Network Inc.";

/// License texts of the assets embedded for the Tab Player.
const BUNDLED_ASSET_LICENSES: [(&str, &str); 3] = [
    (
        "alphaTab",
        include_str!("../resources/alphatab/LICENSE-alphaTab.txt"),
    ),
    (
        "Bravura",
        include_str!("../resources/alphatab/LICENSE-Bravura.txt"),
    ),
    (
        "Sonivox",
        include_str!("../resources/alphatab/LICENSE-sonivox.txt"),
    ),
];

/// Formats the short version banner printed by `--version` / `-V`.
pub fn format_cli_version() -> String {
    format!("{APP_NAME} v{APP_VERSION} ({APP_LICENSE_ID})")
}

/// Formats the full license and third-party notice output printed by `--license`.
pub fn format_cli_license() -> String {
    let asset_licenses: String = BUNDLED_ASSET_LICENSES
        .iter()
        .map(|(name, text)| format!("\n\n=== {name} License (Full Text) ===\n\n{text}"))
        .collect();
    format!(
        "{APP_NAME} v{APP_VERSION}\n\
         License: {APP_LICENSE_ID}\n\
         Source Code: {APP_REPOSITORY}\n\n\
         {LICENSE_NOTICE}\n\n\
         === Third-Party Notices & Trademarks ===\n\
         {THIRD_PARTY_NOTICES}\n\n\
         === GNU General Public License v3.0 (Full Text) ===\n\n\
         {GPL_V3_TEXT}{asset_licenses}"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_gpl_v3_license_is_present() {
        assert!(GPL_V3_TEXT.contains("GNU GENERAL PUBLIC LICENSE"));
        assert!(GPL_V3_TEXT.contains("Version 3, 29 June 2007"));
    }

    #[test]
    fn cli_version_includes_version_and_license_id() {
        let text = format_cli_version();
        assert!(text.contains(APP_VERSION));
        assert!(text.contains("GPL-3.0-only"));
    }

    #[test]
    fn cli_license_includes_source_repo_third_party_and_full_gpl() {
        let text = format_cli_license();
        assert!(text.contains(APP_REPOSITORY));
        assert!(text.contains("Steinberg Media Technologies GmbH"));
        assert!(text.contains("NeuralAmpModeler-rs"));
        assert!(text.contains("GNU GENERAL PUBLIC LICENSE"));
        assert!(text.contains("Mozilla Public License Version 2.0"));
        assert!(text.contains("SIL OPEN FONT LICENSE"));
        assert!(text.contains("Apache License"));
    }
}

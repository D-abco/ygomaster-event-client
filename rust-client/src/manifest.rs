//! The server owner's `launcher.json`: which YgoMaster release players need,
//! plus news and launcher updates. See the README for the format.

use serde_json::Value;

const MANIFEST_URL: &str = "https://jabco.page/ygo/launcher.json";

const TIMEOUT_SECONDS: u64 = 8;
const MAX_TEXT_CHARS: usize = 500;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Manifest {
    /// Release tag the server is compatible with, such as `v1.81`.
    pub ygomaster_version: Option<String>,
    pub event: Option<String>,
    pub news: Option<String>,
    pub launcher: Option<LauncherRelease>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LauncherRelease {
    pub version: String,
    pub url: String,
}

impl Manifest {
    /// The published launcher, if it is newer than this one.
    pub fn launcher_update(&self) -> Option<&LauncherRelease> {
        self.launcher.as_ref().filter(|release| {
            version_numbers(&release.version) > version_numbers(env!("CARGO_PKG_VERSION"))
        })
    }

    /// The required YgoMaster release, if it differs from the installed one.
    pub fn required_change(&self, installed: Option<&str>) -> Option<&str> {
        self.ygomaster_version
            .as_deref()
            .filter(|required| installed.is_some_and(|installed| installed != *required))
    }
}

/// `Ok(None)` means the server owner has not published a manifest.
pub fn fetch() -> Result<Option<Manifest>, String> {
    let response = minreq::get(manifest_url())
        .with_header("User-Agent", crate::installer::USER_AGENT)
        .with_timeout(TIMEOUT_SECONDS)
        .send()
        .map_err(|error| format!("Could not load server news: {error}"))?;

    match response.status_code {
        200 => {}
        404 => return Ok(None),
        code => return Err(format!("Could not load server news: HTTP {code}")),
    }

    let text = response
        .as_str()
        .map_err(|error| format!("Could not read server news: {error}"))?;

    parse(text).map(Some)
}

fn manifest_url() -> String {
    // Lets development builds try a manifest before it is published.
    if cfg!(debug_assertions)
        && let Ok(url) = std::env::var("YGOLAUNCHER_MANIFEST_URL")
    {
        return url;
    }

    MANIFEST_URL.to_owned()
}

fn parse(text: &str) -> Result<Manifest, String> {
    let root: Value = serde_json::from_str(text)
        .map_err(|error| format!("launcher.json is not valid JSON: {error}"))?;

    if !root.is_object() {
        return Err("launcher.json is not an object.".to_owned());
    }

    let text = |value: &Value, key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(|text| text.chars().take(MAX_TEXT_CHARS).collect::<String>())
    };

    let ygomaster_version = text(&root, "ygomaster_version");

    // The tag becomes part of a URL.
    if let Some(version) = &ygomaster_version
        && !version
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || ".-_".contains(character))
    {
        return Err(format!(
            "launcher.json has an invalid version: {version:?}."
        ));
    }

    let launcher = root.get("launcher").and_then(|launcher| {
        Some(LauncherRelease {
            version: text(launcher, "version")?,
            url: text(launcher, "url").filter(|url| url.starts_with("https://"))?,
        })
    });

    Ok(Manifest {
        ygomaster_version,
        event: text(&root, "event"),
        news: text(&root, "news"),
        launcher,
    })
}

/// Splits a version into numbers, so that 1.10 sorts above 1.9.
pub fn version_numbers(version: &str) -> Vec<u32> {
    version
        .split(|character: char| !character.is_ascii_digit())
        .filter_map(|part| part.parse().ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_published_example_is_valid() {
        let manifest = parse(include_str!("../../server/launcher.json")).unwrap();

        assert!(manifest.ygomaster_version.is_some());
        assert!(manifest.launcher.is_some());
    }

    #[test]
    fn every_field_is_optional_and_unknown_ones_are_ignored() {
        assert_eq!(parse("{}").unwrap(), Manifest::default());
        assert_eq!(
            parse(r#"{"later": 1, "news": " "}"#).unwrap(),
            Manifest::default()
        );
        assert!(parse("[]").is_err());
        assert!(parse("<html>").is_err());
    }

    #[test]
    fn unsafe_values_are_rejected() {
        assert!(parse(r#"{"ygomaster_version": "../../other"}"#).is_err());

        let manifest =
            parse(r#"{"launcher": {"version": "9.0", "url": "file:///etc/passwd"}}"#).unwrap();
        assert_eq!(manifest.launcher, None);
    }

    #[test]
    fn only_newer_launchers_are_offered() {
        let offered = |version: &str| {
            Manifest {
                launcher: Some(LauncherRelease {
                    version: version.to_owned(),
                    url: "https://example.com".to_owned(),
                }),
                ..Manifest::default()
            }
            .launcher_update()
            .is_some()
        };

        assert!(offered("v99.0.0"));
        assert!(!offered(env!("CARGO_PKG_VERSION")));
        assert!(!offered("0.0.1"));
        assert!(version_numbers("1.10") > version_numbers("1.9"));
    }

    #[test]
    fn a_version_change_is_required_in_either_direction() {
        let manifest = Manifest {
            ygomaster_version: Some("v1.81".to_owned()),
            ..Manifest::default()
        };

        assert_eq!(manifest.required_change(Some("v1.81")), None);
        assert_eq!(manifest.required_change(Some("v1.80")), Some("v1.81"));
        assert_eq!(manifest.required_change(Some("v1.82")), Some("v1.81"));
        // Installed by hand, so there is nothing to compare.
        assert_eq!(manifest.required_change(None), None);
    }
}

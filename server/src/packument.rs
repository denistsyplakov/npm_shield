//! Package metadata ("packument"): removal of hidden versions and tarball lookup.
//!
//! Version manifests stay raw JSON wherever possible: metadata can take tens of megabytes.

#[cfg(test)]
mod tests;

use std::{borrow::Cow, cmp::Reverse, collections::HashSet};

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use indexmap::IndexMap;
use semver::Version;
use serde::Deserialize;
use serde_json::value::{RawValue, to_raw_value};

use crate::{
    db::Settings,
    filter::{Downloads, passes_filters},
};

/// Manifest fields npm keeps in the abbreviated format, besides the computed `hasInstallScript`.
const ABBREVIATED_FIELDS: [&str; 17] = [
    "name",
    "version",
    "deprecated",
    "dependencies",
    "optionalDependencies",
    "devDependencies",
    "bundleDependencies",
    "peerDependencies",
    "peerDependenciesMeta",
    "bin",
    "directories",
    "dist",
    "engines",
    "_hasShrinkwrap",
    "cpu",
    "os",
    "funding",
];
const INSTALL_SCRIPTS: [&str; 3] = ["preinstall", "install", "postinstall"];

/// A JSON object with unparsed values, in the original order.
type RawObject<'a> = IndexMap<String, &'a RawValue>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Full,
    /// `application/vnd.npm.install-v1+json`
    Abbreviated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionRef {
    pub version: String,
    pub published_at: Option<DateTime<Utc>>,
}

/// Package metadata after filtering.
#[derive(Debug, Clone, Default)]
pub struct Filtered {
    /// `None` when every version is hidden.
    pub body: Option<Vec<u8>>,
    /// Failed the filters and not approved.
    pub hidden: Vec<VersionRef>,
    /// Visible only because of an approval.
    pub approved: Vec<VersionRef>,
    /// Pass the filters without an approval.
    pub passing: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TarballRef {
    pub version: String,
    pub published_at: Option<DateTime<Utc>>,
    /// Path of the tarball in the upstream registry, with the leading slash.
    pub path: String,
}

/// What `dist.tarball` holds in a response. Clients differ in what makes them download through
/// the registry from their settings and what they write to the lock file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TarballLinks {
    /// The public address of the upstream registry.
    Upstream,
    /// The address of this proxy, given without a trailing slash.
    Proxy(String),
    /// No address, so that the client builds it from its own settings.
    Omitted,
}

/// Rebuilds full upstream metadata so that hidden versions are not mentioned in it.
pub fn filter_packument(
    raw: &[u8],
    format: Format,
    approved: &HashSet<String>,
    downloads: Downloads,
    settings: &Settings,
    now: DateTime<Utc>,
) -> Result<Filtered> {
    let mut packument = parse(raw)?;
    let mut time: RawObject = section(&packument, "time")?;
    let mut versions: RawObject = section(&packument, "versions")?;
    let mut tags: IndexMap<String, String> = section(&packument, "dist-tags")?;

    let mut filtered = Filtered::default();
    versions.retain(|version, _| {
        let published_at = published_at(&time, version);
        if passes_filters(published_at, downloads, settings, now) {
            filtered.passing.push(version.clone());
            return true;
        }
        let is_approved = approved.contains(version);
        let list = if is_approved {
            &mut filtered.approved
        } else {
            &mut filtered.hidden
        };
        list.push(VersionRef {
            version: version.clone(),
            published_at,
        });
        is_approved
    });
    if versions.is_empty() {
        return Ok(filtered);
    }

    if let Some(latest) = tags.get_mut("latest")
        && !versions.contains_key(latest)
        && let Some(replacement) = replace_latest(latest, &versions)
    {
        *latest = replacement;
    }
    tags.retain(|_, version| versions.contains_key(version));

    let manifests = versions
        .iter()
        .map(|(version, manifest)| {
            let manifest = match format {
                Format::Full => without_readme(manifest),
                Format::Abbreviated => abbreviate(manifest).map(Cow::Owned),
            };
            Ok((version, manifest.with_context(|| bad_version(version))?))
        })
        .collect::<Result<IndexMap<_, _>>>()?;
    let manifests = to_raw_value(&manifests)?;
    let tags = to_raw_value(&tags)?;

    let modified = time.get("modified").copied();
    time.retain(|key, _| key == "created" || key == "modified" || versions.contains_key(key));
    let time = to_raw_value(&time)?;

    match format {
        Format::Full => {
            packument.shift_remove("readme");
            packument.insert("time".into(), &time);
        }
        Format::Abbreviated => {
            packument.retain(|key, _| key == "name");
            if let Some(modified) = modified {
                packument.insert("modified".into(), modified);
            }
        }
    }
    packument.insert("dist-tags".into(), &tags);
    packument.insert("versions".into(), &manifests);
    filtered.body = Some(serde_json::to_vec(&packument)?);
    Ok(filtered)
}

/// Changes `dist.tarball` of every version in filtered metadata.
pub fn relink_tarballs(body: Vec<u8>, package: &str, links: &TarballLinks) -> Result<Vec<u8>> {
    if *links == TarballLinks::Upstream {
        return Ok(body);
    }
    let mut packument = parse(&body)?;
    let versions: RawObject = section(&packument, "versions")?;
    let versions = versions
        .iter()
        .map(|(version, manifest)| {
            let manifest = relink_tarball(manifest, package, links);
            Ok((version, manifest.with_context(|| bad_version(version))?))
        })
        .collect::<Result<IndexMap<_, _>>>()?;
    let versions = to_raw_value(&versions)?;
    packument.insert("versions".into(), &versions);
    Ok(serde_json::to_vec(&packument)?)
}

fn relink_tarball<'a>(
    manifest: &'a RawValue,
    package: &str,
    links: &TarballLinks,
) -> Result<Cow<'a, RawValue>> {
    let mut fields: RawObject = serde_json::from_str(manifest.get())?;
    // Old manifests may hold anything; what has no usable address stays as it is.
    let Some(mut dist) = fields
        .get("dist")
        .and_then(|dist| serde_json::from_str::<RawObject>(dist.get()).ok())
    else {
        return Ok(Cow::Borrowed(manifest));
    };
    let Some(file) = dist
        .get("tarball")
        .and_then(|url| serde_json::from_str::<String>(url.get()).ok())
        .and_then(|url| Some(url_path(&url)?.rsplit('/').next()?.to_owned()))
        .filter(|file| file.ends_with(".tgz"))
    else {
        return Ok(Cow::Borrowed(manifest));
    };
    let link = match links {
        TarballLinks::Upstream => return Ok(Cow::Borrowed(manifest)),
        TarballLinks::Proxy(url) => Some(to_raw_value(&format!("{url}/{package}/-/{file}"))?),
        TarballLinks::Omitted => None,
    };
    match &link {
        Some(link) => dist.insert("tarball".into(), link),
        None => dist.shift_remove("tarball"),
    };
    let dist = to_raw_value(&dist)?;
    fields.insert("dist".into(), &dist);
    Ok(Cow::Owned(to_raw_value(&fields)?))
}

/// Finds the version whose `dist.tarball` has this file name. `None` if there is none.
pub fn find_tarball(raw: &[u8], file_name: &str) -> Result<Option<TarballRef>> {
    #[derive(Deserialize)]
    struct Manifest {
        dist: Dist,
    }
    #[derive(Deserialize)]
    struct Dist {
        tarball: String,
    }

    let packument = parse(raw)?;
    let versions: RawObject = section(&packument, "versions")?;
    for (version, manifest) in versions {
        // A manifest without a tarball address must not break the other versions.
        let Ok(Manifest { dist }) = serde_json::from_str(manifest.get()) else {
            continue;
        };
        let Some(path) = url_path(&dist.tarball) else {
            continue;
        };
        if path.rsplit('/').next() == Some(file_name) {
            let time = section(&packument, "time")?;
            return Ok(Some(TarballRef {
                published_at: published_at(&time, &version),
                path: path.into(),
                version,
            }));
        }
    }
    Ok(None)
}

/// The manifest of a version given by its number or by a dist-tag. `None` if there is none.
pub fn find_manifest(raw: &[u8], version_or_tag: &str) -> Result<Option<Vec<u8>>> {
    let packument = parse(raw)?;
    let versions: RawObject = section(&packument, "versions")?;
    let tags: IndexMap<String, String> = section(&packument, "dist-tags")?;
    let manifest = versions
        .get(version_or_tag)
        .or_else(|| versions.get(tags.get(version_or_tag)?));
    Ok(manifest.map(|manifest| manifest.get().into()))
}

fn parse(raw: &[u8]) -> Result<RawObject<'_>> {
    serde_json::from_slice(raw).context("некорректные метаданные пакета")
}

/// A top-level field; a missing one and `null` are the same as empty.
fn section<'a, T: Deserialize<'a> + Default>(packument: &RawObject<'a>, key: &str) -> Result<T> {
    let Some(value) = packument.get(key) else {
        return Ok(T::default());
    };
    let value: Option<T> = serde_json::from_str(value.get())
        .with_context(|| format!("некорректное поле {key} в метаданных пакета"))?;
    Ok(value.unwrap_or_default())
}

fn bad_version(version: &str) -> String {
    format!("некорректные метаданные версии {version}")
}

/// `None` also for an unreadable date: the age of such a version cannot be checked.
fn published_at(time: &RawObject, version: &str) -> Option<DateTime<Utc>> {
    let text: String = serde_json::from_str(time.get(version)?.get()).ok()?;
    Some(DateTime::parse_from_rfc3339(&text).ok()?.to_utc())
}

/// The highest visible stable non-deprecated version below the hidden `latest`,
/// otherwise the highest visible one.
fn replace_latest(latest: &str, visible: &RawObject) -> Option<String> {
    let latest = Version::parse(latest).ok();
    // Versions that are not valid semver come last.
    let mut candidates: Vec<_> = visible
        .iter()
        .map(|(version, manifest)| (Version::parse(version).ok(), version, manifest))
        .collect();
    candidates.sort_by_key(|(parsed, ..)| Reverse(parsed.clone()));

    let (_, version, _) = candidates
        .iter()
        .find(|(parsed, _, manifest)| {
            parsed.as_ref().is_some_and(|v| v.pre.is_empty())
                && *parsed < latest
                && !is_deprecated(manifest)
        })
        .or(candidates.first())?;
    Some(version.to_string())
}

fn is_deprecated(manifest: &RawValue) -> bool {
    #[derive(Deserialize)]
    struct Manifest<'a> {
        #[serde(borrow)]
        deprecated: Option<&'a RawValue>,
    }
    serde_json::from_str::<Manifest>(manifest.get())
        .is_ok_and(|manifest| manifest.deprecated.is_some_and(|value| !is_blank(value)))
}

/// A value npm leaves out of the abbreviated format.
fn is_blank(value: &RawValue) -> bool {
    matches!(value.get(), "null" | "false" | "\"\"" | "{}" | "[]")
}

/// Some old manifests carry their own copy of the readme.
fn without_readme(manifest: &RawValue) -> Result<Cow<'_, RawValue>> {
    if !manifest.get().contains("\"readme\"") {
        return Ok(Cow::Borrowed(manifest));
    }
    let mut fields: RawObject = serde_json::from_str(manifest.get())?;
    fields.shift_remove("readme");
    Ok(Cow::Owned(to_raw_value(&fields)?))
}

fn abbreviate(manifest: &RawValue) -> Result<Box<RawValue>> {
    let mut fields: RawObject = serde_json::from_str(manifest.get())?;
    let has_install_script = fields
        .get("scripts")
        .is_some_and(|scripts| has_install_script(scripts));
    fields.retain(|key, value| ABBREVIATED_FIELDS.contains(&key.as_str()) && !is_blank(value));
    let yes = to_raw_value(&true)?;
    if has_install_script {
        fields.insert("hasInstallScript".into(), &yes);
    }
    Ok(to_raw_value(&fields)?)
}

fn has_install_script(scripts: &RawValue) -> bool {
    // Old manifests may hold anything here; what is not an object has no scripts.
    let scripts: RawObject = serde_json::from_str(scripts.get()).unwrap_or_default();
    INSTALL_SCRIPTS
        .iter()
        .any(|name| scripts.get(*name).is_some_and(|script| !is_blank(script)))
}

/// Path of an absolute URL without the query and fragment.
fn url_path(url: &str) -> Option<&str> {
    let (_, rest) = url.split_once("://")?;
    let path = &rest[rest.find('/')?..];
    path.split(['?', '#']).next()
}

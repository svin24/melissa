#![forbid(unsafe_code)]
//! Melissa's release version (owner, 2026-11-28: "date based versioning like ubuntu"; DECISIONS
//! "Release versions: YY.MM.N").
//!
//! | Channel | Form                     | Example                     | From                       |
//! |---------|--------------------------|-----------------------------|----------------------------|
//! | Stable  | `YY.MM.N`                | `26.12.0`                   | git tag `v26.12.0`         |
//! | Beta    | `YY.MM.N-beta.K`         | `26.12.0-beta.2`            | git tag `v26.12.0-beta.2`  |
//! | Edge    | `YY.MM.N-edge.C+g<sha>`  | `26.12.1-edge.1532+g9e2b5f1`| every master build (CI)    |
//! | Dev     | `0.0.0-dev`              | `0.0.0-dev`                 | a local cargo build        |
//!
//! `YY.MM` is the year and month (two digits each), `N` the patch (from 0), `K` the beta number
//! (from 1). For an edge build `C` is the number of commits in its history (`git rev-list --count
//! HEAD`) and the core is the next stable it leads to: the newest release tag it contains moved
//! one patch on (a stable tag) or kept (a beta tag), or the commit's own month if that is later
//! (`scripts/version.sh` computes it). So an edge build sorts after every release it contains and
//! before the next stable, and later master builds sort after earlier ones.
//!
//! Ordering is SemVer precedence (the pre-release words sort `beta` < `dev` < `edge` < none, the
//! numbers numerically); build metadata (`+g<sha>`) only breaks ties, so [`Ord`] agrees with
//! [`Eq`]. The month keeps Ubuntu's leading zero (`27.01.0`), which strict SemVer parsers refuse;
//! it is compared as a number here. Versions from before the scheme (`0.0.2`) still parse, as
//! Stable with year and month 0, and sort before every dated version.

use std::{cmp::Ordering, fmt, str::FromStr};

/// What a version string must look like, as the error says it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("not a Melissa version ({0}): want YY.MM.N, YY.MM.N-beta.K or YY.MM.N-edge.C+g<sha>")]
pub struct ParseError(&'static str);

/// The version this binary was built as: `MELISSA_VERSION` at build time (CI sets it), else
/// [`DEV`].
pub const BUILD: &str = match option_env!("MELISSA_VERSION") {
    Some(v) if !v.is_empty() => v,
    _ => DEV,
};

/// A build without a version from CI (a developer's `cargo build`).
pub const DEV: &str = "0.0.0-dev";

/// Which update channel a version belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Channel {
    Dev,
    Edge,
    Beta,
    Stable,
}

impl Channel {
    /// `edge`, `beta`, `stable`, `dev`: the image tag of the channel (none for dev).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Dev => "dev",
            Self::Edge => "edge",
            Self::Beta => "beta",
            Self::Stable => "stable",
        }
    }

    /// The channel an image tag names (`edge`, `beta`, `stable`).
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "edge" => Some(Self::Edge),
            "beta" => Some(Self::Beta),
            "stable" => Some(Self::Stable),
            _ => None,
        }
    }

    /// "Edge", "Beta", "Stable", "Development build".
    pub fn label(self) -> &'static str {
        match self {
            Self::Dev => "Development build",
            Self::Edge => "Edge",
            Self::Beta => "Beta",
            Self::Stable => "Stable",
        }
    }
}

/// The pre-release part, in SemVer precedence order (lowest first).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Pre {
    /// `-beta.K` (K ≥ 1).
    Beta(u64),
    /// `-dev`: a local build.
    Dev,
    /// `-edge.C`: a master build, C commits of history.
    Edge(u64),
    /// No pre-release: a stable release.
    Release,
}

/// A parsed Melissa version.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Version {
    /// Two-digit year (26 for 2026); 0 for versions from before the scheme.
    pub year: u8,
    /// 1..=12; 0 for versions from before the scheme.
    pub month: u8,
    pub patch: u64,
    pub pre: Pre,
    /// Build metadata after `+` (`g9e2b5f1`), if any.
    pub build: Option<String>,
}

impl Version {
    /// A stable version.
    pub fn stable(year: u8, month: u8, patch: u64) -> Self {
        Self {
            year,
            month,
            patch,
            pre: Pre::Release,
            build: None,
        }
    }

    /// The channel it was published on.
    pub fn channel(&self) -> Channel {
        match self.pre {
            Pre::Release => Channel::Stable,
            Pre::Beta(_) => Channel::Beta,
            Pre::Edge(_) => Channel::Edge,
            Pre::Dev => Channel::Dev,
        }
    }

    /// The version as an image tag: tags can't hold `+`, so it is written `_`
    /// (`26.12.1-edge.1532_g9e2b5f1`).
    pub fn image_tag(&self) -> String {
        self.to_string().replace('+', "_")
    }

    /// The `YY.MM` a stable release also gets as a tag (`26.12`).
    pub fn month_tag(&self) -> String {
        format!("{}.{}", self.year, self.month_str())
    }

    fn month_str(&self) -> String {
        if self.year == 0 {
            self.month.to_string()
        } else {
            format!("{:02}", self.month)
        }
    }

    /// The version of this binary ([`BUILD`]), if it parses.
    pub fn build() -> Option<Self> {
        BUILD.parse().ok()
    }
}

/// A number without a leading zero (or `0`).
fn number(s: &str, what: &'static str) -> Result<u64, ParseError> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) || (s.len() > 1 && s.starts_with('0'))
    {
        return Err(ParseError(what));
    }
    s.parse().map_err(|_| ParseError(what))
}

impl FromStr for Version {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, ParseError> {
        let (rest, build) = match s.split_once('+') {
            Some((r, b)) => {
                let ok = !b.is_empty()
                    && b.split('.').all(|id| {
                        !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
                    });
                if !ok {
                    return Err(ParseError("bad build metadata"));
                }
                (r, Some(b.to_string()))
            }
            None => (s, None),
        };
        let (core, pre) = match rest.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (rest, None),
        };
        let mut parts = core.split('.');
        let (Some(y), Some(m), Some(p), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(ParseError("want three numbers"));
        };
        let year = number(y, "bad year")?;
        let (year, month) = if year == 0 {
            // Before the scheme: 0.0.N.
            (
                0,
                u8::try_from(number(m, "bad month")?).map_err(|_| ParseError("bad month"))?,
            )
        } else {
            if !(10..=99).contains(&year) {
                return Err(ParseError("the year has two digits"));
            }
            // Ubuntu's form: always two digits, 01..12.
            let month: u8 = match (m.len(), m.parse::<u8>()) {
                (2, Ok(v)) if m.bytes().all(|b| b.is_ascii_digit()) && (1..=12).contains(&v) => v,
                _ => return Err(ParseError("the month is 01 to 12")),
            };
            (
                u8::try_from(year).map_err(|_| ParseError("the year has two digits"))?,
                month,
            )
        };
        if year == 0 && month != 0 {
            return Err(ParseError("bad month"));
        }
        let patch = number(p, "bad patch")?;
        let pre = match pre {
            None => Pre::Release,
            Some("dev") => Pre::Dev,
            Some(p) => match p.split_once('.') {
                Some(("beta", k)) => {
                    let k = number(k, "bad beta number")?;
                    if k == 0 {
                        return Err(ParseError("betas count from 1"));
                    }
                    Pre::Beta(k)
                }
                Some(("edge", c)) => Pre::Edge(number(c, "bad edge number")?),
                _ => return Err(ParseError("the pre-release is beta.K, edge.C or dev")),
            },
        };
        Ok(Self {
            year,
            month,
            patch,
            pre,
            build,
        })
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.year, self.month_str(), self.patch)?;
        match self.pre {
            Pre::Release => {}
            Pre::Beta(k) => write!(f, "-beta.{k}")?,
            Pre::Edge(c) => write!(f, "-edge.{c}")?,
            Pre::Dev => f.write_str("-dev")?,
        }
        if let Some(b) = &self.build {
            write!(f, "+{b}")?;
        }
        Ok(())
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> Ordering {
        (self.year, self.month, self.patch, self.pre)
            .cmp(&(other.year, other.month, other.patch, other.pre))
            .then_with(|| self.build.cmp(&other.build))
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        s.parse().unwrap_or_else(|e| panic!("{s}: {e}"))
    }

    #[test]
    fn round_trips() {
        for s in [
            "26.12.0",
            "27.01.3",
            "26.12.0-beta.1",
            "26.12.0-beta.12",
            "26.12.1-edge.1532+g9e2b5f1",
            "26.12.1-edge.0",
            "0.0.0-dev",
            "0.0.2",
        ] {
            assert_eq!(v(s).to_string(), s);
        }
    }

    #[test]
    fn refuses() {
        for s in [
            "",
            "26.12",
            "26.12.0.1",
            "26.1.0",
            "26.13.0",
            "26.00.0",
            "2026.12.0",
            "9.12.0",
            "26.12.01",
            "v26.12.0",
            "26.12.0-beta",
            "26.12.0-beta.0",
            "26.12.0-beta.01",
            "26.12.0-rc.1",
            "26.12.0-edge.x",
            "26.12.0-edge.1+",
            "26.12.0-edge.1+g_1",
            "dev",
            "0.1.0",
        ] {
            assert!(s.parse::<Version>().is_err(), "{s} parsed");
        }
    }

    #[test]
    fn channels() {
        assert_eq!(v("26.12.0").channel(), Channel::Stable);
        assert_eq!(v("26.12.0-beta.1").channel(), Channel::Beta);
        assert_eq!(v("26.12.1-edge.4+gabc").channel(), Channel::Edge);
        assert_eq!(v(DEV).channel(), Channel::Dev);
        assert_eq!(v("0.0.2").channel(), Channel::Stable);
        assert_eq!(Channel::from_tag("beta"), Some(Channel::Beta));
        assert_eq!(Channel::from_tag("latest"), None);
    }

    #[test]
    fn order() {
        // Oldest first: the life of the 26.12 release and what follows.
        let line = [
            "0.0.0-dev",
            "0.0.2",
            "26.11.0-edge.900+gaaaaaaa",
            "26.12.0-beta.1",
            "26.12.0-beta.2",
            "26.12.0-beta.10",
            "26.12.0-edge.950+gbbbbbbb",
            "26.12.0-edge.1000+gccccccc",
            "26.12.0",
            "26.12.1-edge.1001+gddddddd",
            "26.12.1",
            "27.01.0-beta.1",
            "27.01.0",
        ];
        for pair in line.windows(2) {
            assert!(v(pair[0]) < v(pair[1]), "{} < {}", pair[0], pair[1]);
        }
        // Build metadata only breaks ties.
        assert!(v("26.12.1-edge.5+gb") > v("26.12.1-edge.5+ga"));
        assert!(v("26.12.1-edge.6+ga") > v("26.12.1-edge.5+gb"));
        assert_eq!(v("26.12.0").cmp(&v("26.12.0")), Ordering::Equal);
    }

    #[test]
    fn tags() {
        assert_eq!(
            v("26.12.1-edge.7+g1234abc").image_tag(),
            "26.12.1-edge.7_g1234abc"
        );
        assert_eq!(v("27.01.2").month_tag(), "27.01");
        assert_eq!(v("27.01.2").image_tag(), "27.01.2");
    }

    #[test]
    fn build_version_parses() {
        // CI's value or the dev fallback: either way a version.
        assert!(Version::build().is_some(), "{BUILD}");
    }
}

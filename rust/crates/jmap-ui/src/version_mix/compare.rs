// SPDX-FileCopyrightText: 2026 Tobias Mueller <muelli@cryptobitch.de>
// SPDX-License-Identifier: AGPL-3.0-or-later

//! The compare of the versions that the JMAP services report with the version
//! of Evolution's own module, and the text of the bar.

use jmap_backend_core::i18n::{translate, translate_with};
use jmap_backend_core::version;

/// A process that runs a JMAP module apart from Evolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Service {
    /// `evolution-source-registry`, through the account source.
    Accounts,
    /// The address book factory, through the capabilities of a client.
    AddressBooks,
    /// The calendar factory, through the capabilities of a client. It also
    /// serves the task lists and the memo lists.
    Calendars,
}

/// What one source tells about the version of a service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observed {
    /// The service gave this version string.
    Version(String),
    /// The service runs a version from before the version report. A JMAP
    /// backend with capabilities, but without the version capability, is such
    /// a version.
    Older,
    /// The source tells nothing, for example no client is open for it.
    Unknown,
}

/// Returns what the capabilities of an open JMAP book or calendar client tell.
///
/// No capability at all tells nothing. Capabilities without the version
/// capability come from a backend that runs a version from before the report.
pub fn observed_from_capabilities(capabilities: &[String]) -> Observed {
    if capabilities.is_empty() {
        return Observed::Unknown;
    }
    capabilities
        .iter()
        .find_map(|capability| capability.strip_prefix(version::CAPABILITY_PREFIX))
        .map_or(Observed::Older, |text| Observed::Version(text.to_owned()))
}

/// A service that runs a version different from Evolution's own.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Difference {
    pub service: Service,
    /// The version string, or `None` for a version from before the report.
    pub version: Option<String>,
}

/// Returns each service and version that differs from `own`, sorted, each one time.
pub fn differences(own: &str, observed: &[(Service, Observed)]) -> Vec<Difference> {
    let mut found: Vec<Difference> = observed
        .iter()
        .filter_map(|(service, seen)| {
            let version = match seen {
                Observed::Version(version) if version == own => return None,
                Observed::Version(version) => Some(version.clone()),
                Observed::Older => None,
                Observed::Unknown => return None,
            };
            Some(Difference {
                service: *service,
                version,
            })
        })
        .collect();
    found.sort();
    found.dedup();
    found
}

/// The text of the bar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub primary: String,
    pub secondary: String,
}

/// Returns the text of the bar for `differences`, or `None` if there is no difference.
///
/// `sandbox` tells that Evolution runs in a Flatpak sandbox.
pub fn notice(own: &str, differences: &[Difference], sandbox: bool) -> Option<Notice> {
    if differences.is_empty() {
        return None;
    }
    let mut lines = vec![translate_with(c"Evolution runs %1$s.", &[own])];
    for difference in differences {
        let older = translate(c"a version from before 0.8.1");
        let version = difference.version.as_deref().unwrap_or(&older);
        let line = match difference.service {
            Service::Accounts => translate_with(c"The account service runs %1$s.", &[version]),
            Service::AddressBooks => {
                translate_with(c"The address book service runs %1$s.", &[version])
            }
            Service::Calendars => translate_with(c"The calendar service runs %1$s.", &[version]),
        };
        lines.push(line);
    }
    lines.push(if sandbox {
        translate(
            c"To finish the upgrade, quit Evolution, run “flatpak kill org.gnome.Evolution” in a terminal, and start Evolution again.",
        )
    } else {
        translate(
            c"To finish the upgrade, quit Evolution, run “evolution --force-shutdown” in a terminal, and start Evolution again.",
        )
    });
    Some(Notice {
        primary: translate(c"The JMAP services run a different version"),
        secondary: lines.join("\n"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const OWN: &str = "evolution-jmap 0.8.1 (aaaaaaaaaaaa)";
    const OLD: &str = "evolution-jmap 0.8.1~rc2 (bbbbbbbbbbbb)";

    fn version(text: &str) -> Observed {
        Observed::Version(text.to_owned())
    }

    fn list(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn the_version_capability_gives_the_version() {
        let capabilities = list(&[
            "do-initial-query",
            &format!("jmap-version:{OLD}"),
            "refresh-supported",
        ]);
        assert_eq!(observed_from_capabilities(&capabilities), version(OLD));
    }

    #[test]
    fn capabilities_without_the_version_come_from_an_older_backend() {
        let capabilities = list(&["do-initial-query", "refresh-supported"]);
        assert_eq!(observed_from_capabilities(&capabilities), Observed::Older);
    }

    #[test]
    fn no_capabilities_tell_nothing() {
        assert_eq!(observed_from_capabilities(&[]), Observed::Unknown);
    }

    #[test]
    fn the_same_version_everywhere_is_no_difference() {
        let observed = [
            (Service::Accounts, version(OWN)),
            (Service::AddressBooks, version(OWN)),
            (Service::Calendars, version(OWN)),
        ];
        assert_eq!(differences(OWN, &observed), []);
        assert_eq!(notice(OWN, &[], false), None);
    }

    #[test]
    fn an_unknown_version_is_no_difference() {
        let observed = [
            (Service::Accounts, Observed::Unknown),
            (Service::Calendars, Observed::Unknown),
        ];
        assert_eq!(differences(OWN, &observed), []);
    }

    #[test]
    fn another_version_string_is_a_difference() {
        let observed = [
            (Service::AddressBooks, version(OWN)),
            (Service::Calendars, version(OLD)),
        ];
        assert_eq!(
            differences(OWN, &observed),
            [Difference {
                service: Service::Calendars,
                version: Some(OLD.to_owned()),
            }]
        );
    }

    #[test]
    fn a_service_from_before_the_version_report_is_a_difference() {
        let observed = [(Service::AddressBooks, Observed::Older)];
        assert_eq!(
            differences(OWN, &observed),
            [Difference {
                service: Service::AddressBooks,
                version: None,
            }]
        );
    }

    #[test]
    fn many_sources_of_one_service_give_one_difference() {
        let observed = [
            (Service::Calendars, version(OLD)),
            (Service::Accounts, version(OLD)),
            (Service::Calendars, version(OLD)),
            (Service::Calendars, version(OWN)),
        ];
        assert_eq!(
            differences(OWN, &observed),
            [
                Difference {
                    service: Service::Accounts,
                    version: Some(OLD.to_owned()),
                },
                Difference {
                    service: Service::Calendars,
                    version: Some(OLD.to_owned()),
                },
            ]
        );
    }

    #[test]
    fn the_notice_names_each_version_and_the_restart_steps() {
        let found = differences(
            OWN,
            &[
                (Service::Accounts, version(OLD)),
                (Service::AddressBooks, Observed::Older),
            ],
        );
        let notice = notice(OWN, &found, false).expect("a difference gives a notice");
        assert_eq!(notice.primary, "The JMAP services run a different version");
        assert_eq!(
            notice.secondary,
            format!(
                "Evolution runs {OWN}.\n\
                 The account service runs {OLD}.\n\
                 The address book service runs a version from before 0.8.1.\n\
                 To finish the upgrade, quit Evolution, run “evolution --force-shutdown” in a terminal, and start Evolution again."
            )
        );
    }

    #[test]
    fn in_a_sandbox_the_notice_names_the_command_of_flatpak() {
        let found = differences(OWN, &[(Service::Calendars, version(OLD))]);
        let notice = notice(OWN, &found, true).expect("a difference gives a notice");
        assert_eq!(
            notice.secondary,
            format!(
                "Evolution runs {OWN}.\n\
                 The calendar service runs {OLD}.\n\
                 To finish the upgrade, quit Evolution, run “flatpak kill org.gnome.Evolution” in a terminal, and start Evolution again."
            )
        );
    }
}

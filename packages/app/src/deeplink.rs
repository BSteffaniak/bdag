//! Dagster web UI links → screens.
//!
//! Handles the shapes the UI produces, e.g.
//!
//! * `/asset-groups~key:"*orders*"/silver/eu/orders?…` → assets filtered to
//!   `key:"*orders*"`, `silver/eu/orders` selected
//! * `/assets/silver/eu/orders` → that asset
//! * `/assets?asset-selection=…` → assets filtered
//! * `/locations/<repo@loc>/asset-groups/<group>` → assets in that group
//! * `/runs/<id>` → the run; `/runs/b/<id>` and `/overview/backfills/<id>` → the backfill
//! * `/locations/<repo@loc>/sensors/<name>` and `…/schedules/<name>` → that instigator
//! * `/runs`, `/overview/automation`, `/automation`, `/overview/backfills`,
//!   `/deployment/locations`, `/locations` → the tab

use bdag_assistant_models::{Screen, Target};

/// What a link opens.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Link {
    /// The thing to select.
    pub target: Option<Target>,
    /// A tab filter to apply first.
    pub filter: Option<(Screen, String)>,
}

/// Decode `%XX` escapes and `+` (query strings only).
fn percent_decode(text: &str, plus_is_space: bool) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or("");
                if let Ok(b) = u8::from_str_radix(hex, 16) {
                    out.push(b);
                    i += 3;
                    continue;
                }
                out.push(b'%');
            }
            b'+' if plus_is_space => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == name).then(|| percent_decode(v, true))
    })
}

/// `repo@location` → location.
fn location_of(segment: &str) -> String {
    segment
        .rsplit_once('@')
        .map_or(segment, |(_, loc)| loc)
        .to_owned()
}

/// Parse a Dagster web UI URL (or just its path).
#[must_use]
#[allow(clippy::too_many_lines)] // one arm per web UI route
pub fn parse(url: &str) -> Link {
    let url = url.trim();
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let path_and_query = if url.contains("://") {
        after_scheme.find('/').map_or("/", |i| &after_scheme[i..])
    } else {
        after_scheme
    };
    let (path, query) = path_and_query
        .split_once('?')
        .unwrap_or((path_and_query, ""));
    let path = path.split('#').next().unwrap_or(path);
    // Segments stay encoded until split so `%2F` inside a key survives.
    let raw: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    let seg = |i: usize| raw.get(i).map(|s| percent_decode(s, false));

    let mut link = Link::default();
    let Some(first) = seg(0) else {
        return link;
    };

    if let Some(selection) = first.strip_prefix("asset-groups~") {
        link.filter = Some((Screen::Assets, selection.to_owned()));
        let key: Vec<String> = raw[1..].iter().map(|s| percent_decode(s, false)).collect();
        if !key.is_empty() {
            link.target = Some(Target::Asset { key: key.join("/") });
        }
        return link;
    }

    match first.as_str() {
        "assets" | "asset-groups" => {
            if let Some(selection) = query_param(query, "asset-selection") {
                link.filter = Some((Screen::Assets, selection));
            }
            let key: Vec<String> = raw[1..].iter().map(|s| percent_decode(s, false)).collect();
            if key.is_empty() {
                link.target.get_or_insert(Target::Screen {
                    screen: Screen::Assets,
                    filter: None,
                });
            } else {
                link.target = Some(Target::Asset { key: key.join("/") });
            }
        }
        "runs" => match (seg(1).as_deref(), seg(2)) {
            (Some("b"), Some(id)) => link.target = Some(Target::Backfill { id }),
            (Some(id), _) if id != "b" => {
                link.target = Some(Target::Run {
                    run_id: id.to_owned(),
                });
            }
            _ => {
                link.target = Some(Target::Screen {
                    screen: Screen::Runs,
                    filter: None,
                });
            }
        },
        "overview" => match (seg(1).as_deref(), seg(2)) {
            (Some("backfills"), Some(id)) => link.target = Some(Target::Backfill { id }),
            (Some("backfills"), None) => {
                link.target = Some(Target::Screen {
                    screen: Screen::Backfills,
                    filter: None,
                });
            }
            (Some("automation" | "sensors" | "schedules"), _) => {
                link.target = Some(Target::Screen {
                    screen: Screen::Automation,
                    filter: None,
                });
            }
            (Some("activity"), _) => {
                link.target = Some(Target::Screen {
                    screen: Screen::Runs,
                    filter: None,
                });
            }
            _ => {}
        },
        "automation" => {
            link.target = Some(Target::Screen {
                screen: Screen::Automation,
                filter: None,
            });
        }
        "deployment" => {
            link.target = Some(Target::Screen {
                screen: Screen::Locations,
                filter: None,
            });
        }
        "locations" => {
            let location = seg(1).map(|s| location_of(&s));
            match (seg(2).as_deref(), seg(3), location) {
                (Some("sensors" | "schedules"), Some(name), location) => {
                    link.target = Some(Target::Instigator { name, location });
                }
                (Some("asset-groups"), Some(group), Some(location)) => {
                    link.filter = Some((
                        Screen::Assets,
                        format!("group:{group} code_location:{location}"),
                    ));
                    link.target = Some(Target::Screen {
                        screen: Screen::Assets,
                        filter: None,
                    });
                }
                (_, _, Some(name)) => link.target = Some(Target::Location { name }),
                _ => {
                    link.target = Some(Target::Screen {
                        screen: Screen::Locations,
                        filter: None,
                    });
                }
            }
        }
        _ => {}
    }
    link
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn asset_group_link_with_selection() {
        let link = parse(
            "https://dagster.example.com/asset-groups~key%3A%22*orders*%22/silver%2Feu%2Forders%2Forders_daily?expanded=global%40global%3Asales&open-nodes%5B0%5D=ingest_eu",
        );
        assert_eq!(
            link.filter,
            Some((Screen::Assets, r#"key:"*orders*""#.to_owned()))
        );
        assert_eq!(
            link.target,
            Some(Target::Asset {
                key: "silver/eu/orders/orders_daily".to_owned()
            })
        );
    }

    #[test]
    fn asset_paths() {
        assert_eq!(
            parse("http://localhost:3000/assets/silver/eu/x").target,
            Some(Target::Asset {
                key: "silver/eu/x".to_owned()
            })
        );
        let link = parse("/assets?asset-selection=group%3Asales+kind%3Apostgres");
        assert_eq!(
            link.filter,
            Some((Screen::Assets, "group:sales kind:postgres".to_owned()))
        );
    }

    #[test]
    fn runs_backfills_instigators() {
        assert_eq!(
            parse("https://h/runs/0a1b2c").target,
            Some(Target::Run {
                run_id: "0a1b2c".to_owned()
            })
        );
        assert_eq!(
            parse("https://h/runs/b/zxsctyqq?tab=partitions").target,
            Some(Target::Backfill {
                id: "zxsctyqq".to_owned()
            })
        );
        assert_eq!(
            parse("https://h/locations/__repository__@analytics/sensors/orders_sensor").target,
            Some(Target::Instigator {
                name: "orders_sensor".to_owned(),
                location: Some("analytics".to_owned())
            })
        );
        let group = parse("https://h/locations/__repository__@ingest_eu/asset-groups/sales");
        assert_eq!(
            group.filter,
            Some((
                Screen::Assets,
                "group:sales code_location:ingest_eu".to_owned()
            ))
        );
        assert_eq!(
            parse("https://h/overview/automation").target,
            Some(Target::Screen {
                screen: Screen::Automation,
                filter: None
            })
        );
    }

    #[test]
    fn percent_decoding() {
        assert_eq!(percent_decode("a%2Fb%20c+d", false), "a/b c+d");
        assert_eq!(percent_decode("a+b", true), "a b");
        assert_eq!(percent_decode("bad%zz", false), "bad%zz");
    }
}

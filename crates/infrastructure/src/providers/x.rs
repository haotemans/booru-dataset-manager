//! Read-only X link analysis. No HTTP client, credentials, database, or download job.
//! Post IDs are decimal strings; they are not v7 signed integer source keys.
use serde::Serialize;
use std::collections::BTreeSet;

/// Snapshot of the public Post: Read rate, not an account-specific quote or
/// an upper bound. No expansion, media, timeline or retry is priced here.
pub const RATE_CHECKED: &str = "2026-12-16";
const POST_READ_MICROUSD: u32 = 5_000;

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Reference<'a> {
    pub post_id: &'a str,
    /// Original link minus tracking parameters and fragment. A path handle
    /// does not establish the author's ID or bind a local artist.
    pub source_url: &'a str,
    /// One-based URL selection only. Not an authoritative media_key or page.
    pub photo_hint: Option<u8>,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Budget {
    NoLimitProvided,
    EstimateExceedsLimit,
    TotalCostUnknown,
}

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Preview<'a> {
    /// In paste order, preserving distinct photo selections and input positions.
    pub references: Vec<Reference<'a>>,
    /// One lookup per distinct post, in first-seen order.
    pub post_ids: Vec<&'a str>,
    pub post_read_estimate_microusd: u32,
    pub budget: Budget,
}

#[derive(Debug, PartialEq, Eq)]
pub enum InvalidBatch {
    Size,
    InvalidLink { index: usize },
}

fn reference(url: &str) -> Option<Reference<'_>> {
    if url.len() > 2048
        || !url
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && byte != b'\\')
    {
        return None;
    }
    // Validate the literal authority and path before any normalization. Do not
    // follow shorteners or accept username/password, :port, escapes or dot paths.
    let source_url = url.split(['?', '#']).next()?;
    let (scheme, rest) = source_url.split_once("://")?;
    let (host, path) = rest.split_once('/')?;
    if !scheme.eq_ignore_ascii_case("https")
        || !matches!(
            host.to_ascii_lowercase().as_str(),
            "x.com" | "www.x.com" | "twitter.com" | "www.twitter.com" | "mobile.twitter.com"
        )
    {
        return None;
    }

    let path = path.strip_suffix('/').unwrap_or(path);
    let mut pieces = path.split('/');
    let handle = pieces.next()?;
    if !(1..=15).contains(&handle.len())
        || !handle
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_')
    {
        return None;
    }
    match (handle, pieces.next()?) {
        ("i", "web") if pieces.next()? == "status" => {}
        (_, "status") => {}
        _ => return None,
    }
    let post_id = pieces.next()?;
    if post_id.starts_with('0') || !post_id.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    post_id.parse::<u64>().ok()?;
    let photo_hint = match pieces.next() {
        None => None,
        Some("photo") => match pieces.next()?.as_bytes() {
            [n @ b'1'..=b'4'] if pieces.next().is_none() => Some(*n - b'0'),
            _ => return None,
        },
        _ => return None,
    };
    Some(Reference {
        post_id,
        source_url,
        photo_hint,
    })
}

/// No partial acceptance: a malformed line rejects the batch without echoing
/// its content. Client budget input can only signal a shortfall, never approve.
pub fn preflight(
    links: &[String],
    post_read_budget_microusd: Option<u32>,
) -> Result<Preview<'_>, InvalidBatch> {
    if !(1..=100).contains(&links.len()) {
        return Err(InvalidBatch::Size);
    }
    let mut references = Vec::with_capacity(links.len());
    let mut seen = BTreeSet::new();
    let mut post_ids = Vec::new();
    for (index, url) in links.iter().enumerate() {
        let link = reference(url).ok_or(InvalidBatch::InvalidLink { index })?;
        if seen.insert(link.post_id) {
            post_ids.push(link.post_id);
        }
        references.push(link);
    }
    // Bounded by 100 inputs. This is a scenario calculation, not a charge.
    let post_read_estimate_microusd = post_ids.len() as u32 * POST_READ_MICROUSD;
    let budget = match post_read_budget_microusd {
        None => Budget::NoLimitProvided,
        Some(limit) if limit < post_read_estimate_microusd => Budget::EstimateExceedsLimit,
        Some(_) => Budget::TotalCostUnknown,
    };
    Ok(Preview {
        references,
        post_ids,
        post_read_estimate_microusd,
        budget,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_ambiguous_hosts_paths_and_noncanonical_ids() {
        for url in [
            "https://x.com.evil.invalid/a/status/1",
            "https://x.com@evil.invalid/a/status/1",
            "https://token@x.com/a/status/1",
            "http://x.com/a/status/1",
            "https://x.com:443/a/status/1",
            "https://t.co/short",
            "https://x.com/a/status/0",
            "https://x.com/a/status/01",
            "https://x.com/a/status/+5",
            "https://x.com/a/status/",
            "https://x.com/a/status/18446744073709551616",
            "https://x.com/a/status/1/video/1",
            "https://x.com/a/status/1/photo/0",
            "https://x.com/a/status/1/photo/01",
            "https://x.com/a/status/1/photo/5",
            "https://x.com/a/status/1/photo/1/extra",
            "https://x.com/a/status/1//",
            "https://x.com/a/../b/status/1",
            "https://x.com/a/status/%31",
            "https://x.com/a/status/1?x=1\n",
            "https://x.com/username_too_long/status/1",
            "https://x.com/i/web/status/1/photo",
            "https://x.com/a/status/11\\@example.org",
            "https://x.com/a/status/1?x= a",
        ] {
            assert!(reference(url).is_none(), "{url}");
        }
    }

    #[test]
    fn strict_batch_limits_reject_partial_plans_and_return_only_bad_position() {
        let mut links = vec![String::from("https://x.com/i/status/7"); 100];
        assert_eq!(preflight(&[], None), Err(InvalidBatch::Size));
        assert_eq!(preflight(&links, None).unwrap().post_ids, ["7"]);
        links.push(links[0].clone());
        assert_eq!(preflight(&links, None), Err(InvalidBatch::Size));
        links.pop();
        links[53].push_str(&format!("?token={}", "a".repeat(2048)));
        assert_eq!(
            preflight(&links, None),
            Err(InvalidBatch::InvalidLink { index: 53 })
        );
    }

    #[test]
    fn distinct_posts_not_handles_or_selectors_drive_the_budget_estimate() {
        let links = [
            "https://X.COM/i/status/100/photo/4/?s=tracking#private",
            "https://mobile.twitter.com/a/status/99/",
            "https://www.x.com/a/status/100",
            "https://www.twitter.com/i/web/status/100/photo/3",
        ]
        .map(String::from);
        let plan = preflight(&links, None).unwrap();
        assert_eq!(
            plan.references[0].source_url,
            "https://X.COM/i/status/100/photo/4/"
        );
        assert_eq!(plan.references[0].photo_hint, Some(4));
        assert_eq!(plan.references[1].photo_hint, None);
        assert_eq!(plan.references[3].photo_hint, Some(3));
        assert_eq!(plan.post_ids, ["100", "99"]);
        assert_eq!(plan.post_read_estimate_microusd, 10_000);
        assert_eq!(plan.budget, Budget::NoLimitProvided);
        assert_eq!(
            preflight(&links, Some(0)).unwrap().budget,
            Budget::EstimateExceedsLimit
        );
        for cap in [10_000, u32::MAX] {
            assert_eq!(
                preflight(&links, Some(cap)).unwrap().budget,
                Budget::TotalCostUnknown
            );
        }
    }
}

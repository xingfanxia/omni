//! Redis keys for cached search responses and AI answers.
//!
//! A key is the SHA-256 of a canonical JSON document holding everything that changes the
//! cached value, starting with who asks: `admin` (admin access, no permission filter) or the
//! caller's address and current groups, which are what the permission filter is built from.
//! JSON gives every field a name and every string and list its own boundaries, so two
//! different requests cannot produce the same document; lists whose order does not change
//! the result are sorted so that equivalent requests share an entry. The prefixes carry a
//! version, so entries written under an older scheme are never read.

use crate::models::{SearchMode, SearchRequest};
use serde::Serialize;
use serde_json::{Value as JsonValue, json};
use sha2::{Digest, Sha256};
use shared::models::{AttributeFilter, UserConfiguration};
use std::collections::BTreeMap;
use time::format_description::well_known::Rfc3339;

const SEARCH_PREFIX: &str = "search:v2:";
const AI_ANSWER_PREFIX: &str = "ai_answer:v2:";

/// Who a cached value belongs to.
#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Principal<'a> {
    /// Admin access: no permission filter.
    Admin,
    /// The permission filter is built from the address and the groups.
    User {
        email: &'a str,
        groups: Vec<&'a str>,
    },
}

fn principal<'a>(request: &'a SearchRequest, user_groups: &'a [String]) -> Principal<'a> {
    match request.user_email.as_deref() {
        Some(email) => Principal::User {
            email,
            groups: sorted_unique(user_groups.iter().map(String::as_str)),
        },
        None => Principal::Admin,
    }
}

fn sorted_unique<'a>(items: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut items: Vec<&str> = items.collect();
    items.sort_unstable();
    items.dedup();
    items
}

/// `None` and an empty list stay distinct (null and []): treating them alike is not needed
/// for a cache and would rest on how each filter treats an empty list.
fn sorted_list<'a, T: AsRef<str> + 'a>(items: Option<&'a [T]>) -> Option<Vec<&'a str>> {
    items.map(|items| sorted_unique(items.iter().map(|item| item.as_ref())))
}

/// Each variant tagged: `Exact([a, b])` and `AnyOf([a, b])` serialize alike untagged.
fn canonical_attribute_filter(filter: &AttributeFilter) -> JsonValue {
    match filter {
        AttributeFilter::Exact(value) => json!({ "exact": value }),
        AttributeFilter::AnyOf(values) => {
            // OR of the values: order does not matter.
            let mut values: Vec<String> = values.iter().map(|v| v.to_string()).collect();
            values.sort_unstable();
            values.dedup();
            json!({ "any_of": values })
        }
        AttributeFilter::Range { gte, lte } => json!({ "range": { "gte": gte, "lte": lte } }),
    }
}

fn attribute_filters(request: &SearchRequest) -> Option<BTreeMap<&str, JsonValue>> {
    request.attribute_filters.as_ref().map(|filters| {
        filters
            .iter()
            .map(|(name, filter)| (name.as_str(), canonical_attribute_filter(filter)))
            .collect()
    })
}

#[derive(Serialize)]
struct SearchKey<'a> {
    principal: Principal<'a>,
    query: &'a str,
    original_query: Option<&'a str>,
    mode: &'a SearchMode,
    limit: i64,
    offset: i64,
    include_facets: bool,
    source_types: Option<Vec<&'a str>>,
    content_types: Option<Vec<&'a str>>,
    attribute_filters: Option<BTreeMap<&'a str, JsonValue>>,
    date_after: Option<String>,
    date_before: Option<String>,
    person_filters: Option<Vec<&'a str>>,
    document_id: Option<&'a str>,
    user_configuration: &'a UserConfiguration,
}

#[derive(Serialize)]
struct AiAnswerKey<'a> {
    principal: Principal<'a>,
    /// Trimmed and lowercased, as before: the same question in another case shares an answer.
    query: String,
    mode: &'a SearchMode,
    limit: i64,
    offset: i64,
    source_types: Option<Vec<&'a str>>,
    content_types: Option<Vec<&'a str>>,
    attribute_filters: Option<BTreeMap<&'a str, JsonValue>>,
    user_configuration: &'a UserConfiguration,
}

fn hashed(prefix: &str, key: &impl Serialize) -> Option<String> {
    let canonical = serde_json::to_vec(key).ok()?;
    Some(format!("{prefix}{:x}", Sha256::digest(&canonical)))
}

fn source_types(request: &SearchRequest) -> Option<Vec<&str>> {
    request
        .source_types
        .as_ref()
        .map(|types| sorted_unique(types.iter().map(|t| t.as_str())))
}

/// The response-cache key of a search, after the query is parsed into `request` (the
/// cleaned query, merged filters, `date_filter`, `person_filters`) and the caller's
/// groups are resolved. `None` when the key cannot be built: then nothing is cached.
pub fn search_cache_key(request: &SearchRequest, user_groups: &[String]) -> Option<String> {
    let date = request.date_filter.as_ref();
    let format = |t: &time::OffsetDateTime| t.format(&Rfc3339).ok();
    let key = SearchKey {
        principal: principal(request, user_groups),
        query: &request.query,
        original_query: request.original_user_query.as_deref(),
        mode: request.search_mode(),
        limit: request.limit(),
        offset: request.offset(),
        include_facets: request.include_facets(),
        source_types: source_types(request),
        content_types: sorted_list(request.content_types.as_deref()),
        attribute_filters: attribute_filters(request),
        date_after: date.and_then(|d| d.after.as_ref()).and_then(format),
        date_before: date.and_then(|d| d.before.as_ref()).and_then(format),
        person_filters: sorted_list(request.person_filters.as_deref()),
        document_id: request.document_id.as_deref(),
        user_configuration: &request.user_configuration,
    };
    if date.is_some_and(|d| {
        (d.after.is_some() && key.date_after.is_none())
            || (d.before.is_some() && key.date_before.is_none())
    }) {
        return None;
    }
    hashed(SEARCH_PREFIX, &key)
}

/// The cache key of an AI answer: its context is a permission-filtered search, so the key
/// holds the caller and the filters as the search key does. `None`: nothing is cached.
pub fn ai_answer_cache_key(request: &SearchRequest, user_groups: &[String]) -> Option<String> {
    let key = AiAnswerKey {
        principal: principal(request, user_groups),
        query: request.query.trim().to_lowercase(),
        mode: request.search_mode(),
        limit: request.limit(),
        offset: request.offset(),
        source_types: source_types(request),
        content_types: sorted_list(request.content_types.as_deref()),
        attribute_filters: attribute_filters(request),
        user_configuration: &request.user_configuration,
    };
    hashed(AI_ANSWER_PREFIX, &key)
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::SourceType;
    use shared::models::DateFilter;
    use std::collections::HashMap;
    use time::macros::datetime;

    fn base() -> SearchRequest {
        SearchRequest {
            query: "foo".to_string(),
            original_user_query: Some("foo".to_string()),
            mode: Some(SearchMode::Semantic),
            limit: Some(20),
            offset: Some(0),
            include_facets: Some(true),
            ..Default::default()
        }
    }

    fn as_user(mut request: SearchRequest, email: &str) -> SearchRequest {
        request.user_email = Some(email.to_string());
        request
    }

    fn key(request: &SearchRequest, groups: &[&str]) -> String {
        let groups: Vec<String> = groups.iter().map(|g| g.to_string()).collect();
        search_cache_key(request, &groups).unwrap()
    }

    #[test]
    fn admin_person_filter_does_not_collide_with_that_user() {
        // The reported collision: an admin search for "foo by:alice@x" (cleaned to "foo" with a
        // person filter) hashed like alice's own search for "foo".
        let mut admin = base();
        admin.person_filters = Some(vec!["alice@x".to_string()]);
        let alice = as_user(base(), "alice@x");
        assert_ne!(key(&admin, &[]), key(&alice, &[]));
    }

    #[test]
    fn admin_and_user_differ() {
        assert_ne!(key(&base(), &[]), key(&as_user(base(), "alice@x"), &[]));
    }

    #[test]
    fn same_user_with_other_groups_differs() {
        let alice = as_user(base(), "alice@x");
        assert_ne!(key(&alice, &["eng@x"]), key(&alice, &[]));
        assert_ne!(key(&alice, &["eng@x"]), key(&alice, &["ops@x"]));
    }

    #[test]
    fn reordered_lists_that_mean_the_same_share_a_key() {
        let alice = as_user(base(), "alice@x");
        assert_eq!(
            key(&alice, &["eng@x", "ops@x"]),
            key(&alice, &["ops@x", "eng@x", "eng@x"])
        );
        let (mut a, mut b) = (alice.clone(), alice.clone());
        a.source_types = Some(vec![SourceType::Gmail, SourceType::Slack]);
        b.source_types = Some(vec![SourceType::Slack, SourceType::Gmail]);
        a.content_types = Some(vec!["pdf".into(), "doc".into()]);
        b.content_types = Some(vec!["doc".into(), "pdf".into()]);
        a.person_filters = Some(vec!["sam".into(), "kim".into()]);
        b.person_filters = Some(vec!["kim".into(), "sam".into()]);
        a.attribute_filters = Some(HashMap::from([(
            "sender".to_string(),
            AttributeFilter::AnyOf(vec![json!("x"), json!("y")]),
        )]));
        b.attribute_filters = Some(HashMap::from([(
            "sender".to_string(),
            AttributeFilter::AnyOf(vec![json!("y"), json!("x")]),
        )]));
        assert_eq!(key(&a, &[]), key(&b, &[]));
    }

    #[test]
    fn exact_array_and_any_of_differ() {
        let (mut a, mut b) = (base(), base());
        a.attribute_filters = Some(HashMap::from([(
            "labels".to_string(),
            AttributeFilter::Exact(json!(["x", "y"])),
        )]));
        b.attribute_filters = Some(HashMap::from([(
            "labels".to_string(),
            AttributeFilter::AnyOf(vec![json!("x"), json!("y")]),
        )]));
        assert_ne!(key(&a, &[]), key(&b, &[]));
    }

    /// One change per field, several values each: no two requests may share a key.
    #[test]
    fn requests_differing_in_one_field_never_collide() {
        type Change = Box<dyn Fn(&mut SearchRequest, &mut Vec<String>)>;
        let changes: Vec<(&str, Change)> = vec![
            ("query", Box::new(|r, _| r.query = "fo".into())),
            ("query2", Box::new(|r, _| r.query = "foo ".into())),
            (
                "original",
                Box::new(|r, _| r.original_user_query = Some("foo by:x".into())),
            ),
            (
                "original none",
                Box::new(|r, _| r.original_user_query = None),
            ),
            ("mode", Box::new(|r, _| r.mode = Some(SearchMode::Hybrid))),
            ("mode none", Box::new(|r, _| r.mode = None)),
            ("limit", Box::new(|r, _| r.limit = Some(21))),
            ("offset", Box::new(|r, _| r.offset = Some(20))),
            ("facets", Box::new(|r, _| r.include_facets = Some(false))),
            (
                "sources",
                Box::new(|r, _| r.source_types = Some(vec![SourceType::Gmail])),
            ),
            (
                "sources empty",
                Box::new(|r, _| r.source_types = Some(vec![])),
            ),
            (
                "content",
                Box::new(|r, _| r.content_types = Some(vec!["pdf".into()])),
            ),
            (
                "content empty",
                Box::new(|r, _| r.content_types = Some(vec![])),
            ),
            (
                "person",
                Box::new(|r, _| r.person_filters = Some(vec!["alice@x".into()])),
            ),
            (
                "person2",
                Box::new(|r, _| r.person_filters = Some(vec!["alice@".into(), "x".into()])),
            ),
            (
                "attr",
                Box::new(|r, _| {
                    r.attribute_filters = Some(HashMap::from([(
                        "a".into(),
                        AttributeFilter::Exact(json!("b")),
                    )]))
                }),
            ),
            (
                "attr2",
                Box::new(|r, _| {
                    r.attribute_filters = Some(HashMap::from([(
                        "a".into(),
                        AttributeFilter::Exact(json!("c")),
                    )]))
                }),
            ),
            (
                "attr range",
                Box::new(|r, _| {
                    r.attribute_filters = Some(HashMap::from([(
                        "a".into(),
                        AttributeFilter::Range {
                            gte: Some(json!("b")),
                            lte: None,
                        },
                    )]))
                }),
            ),
            (
                "after",
                Box::new(|r, _| {
                    r.date_filter = Some(DateFilter {
                        after: Some(datetime!(2026-12-01 0:00 UTC)),
                        before: None,
                    })
                }),
            ),
            (
                "before",
                Box::new(|r, _| {
                    r.date_filter = Some(DateFilter {
                        after: None,
                        before: Some(datetime!(2026-12-01 0:00 UTC)),
                    })
                }),
            ),
            (
                "document",
                Box::new(|r, _| r.document_id = Some("01ABC".into())),
            ),
            (
                "timezone",
                Box::new(|r, _| r.user_configuration.timezone = Some("UTC".into())),
            ),
            (
                "user",
                Box::new(|r, _| r.user_email = Some("alice@x".into())),
            ),
            (
                "user2",
                Box::new(|r, _| r.user_email = Some("bob@x".into())),
            ),
            (
                "user groups",
                Box::new(|r, g| {
                    r.user_email = Some("alice@x".into());
                    g.push("eng@x".into());
                }),
            ),
            (
                "user two groups",
                Box::new(|r, g| {
                    r.user_email = Some("alice@x".into());
                    g.push("eng@x".into());
                    g.push("ops@x".into());
                }),
            ),
            (
                "user group shift",
                Box::new(|r, g| {
                    r.user_email = Some("alice@x".into());
                    g.push("eng@xops@x".into());
                }),
            ),
            ("limit2", Box::new(|r, _| r.limit = Some(19))),
        ];
        let mut seen: HashMap<String, &str> = HashMap::new();
        let base_groups: Vec<String> = vec![];
        seen.insert(search_cache_key(&base(), &base_groups).unwrap(), "base");
        for (name, change) in &changes {
            let mut request = base();
            let mut groups = Vec::new();
            change(&mut request, &mut groups);
            let k = search_cache_key(&request, &groups).unwrap();
            if let Some(other) = seen.insert(k, name) {
                panic!("{name} collides with {other}");
            }
        }
    }

    #[test]
    fn keys_are_versioned() {
        assert!(key(&base(), &[]).starts_with("search:v2:"));
        assert!(
            ai_answer_cache_key(&base(), &[])
                .unwrap()
                .starts_with("ai_answer:v2:")
        );
    }

    #[test]
    fn ai_answers_are_kept_per_caller() {
        let groups = vec!["eng@x".to_string()];
        let alice = as_user(base(), "alice@x");
        let bob = as_user(base(), "bob@x");
        assert_ne!(
            ai_answer_cache_key(&alice, &[]).unwrap(),
            ai_answer_cache_key(&bob, &[]).unwrap()
        );
        assert_ne!(
            ai_answer_cache_key(&alice, &groups).unwrap(),
            ai_answer_cache_key(&alice, &[]).unwrap()
        );
        assert_ne!(
            ai_answer_cache_key(&alice, &[]).unwrap(),
            ai_answer_cache_key(&base(), &[]).unwrap()
        );
        let mut notion = alice.clone();
        notion.source_types = Some(vec![SourceType::Notion]);
        assert_ne!(
            ai_answer_cache_key(&alice, &[]).unwrap(),
            ai_answer_cache_key(&notion, &[]).unwrap()
        );
        let mut shouted = alice.clone();
        shouted.query = "  FOO ".into();
        assert_eq!(
            ai_answer_cache_key(&alice, &[]).unwrap(),
            ai_answer_cache_key(&shouted, &[]).unwrap()
        );
    }
}

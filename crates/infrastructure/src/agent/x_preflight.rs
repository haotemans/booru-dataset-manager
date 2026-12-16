use super::{control_params::XPreflightArgs, ServiceReply};
use serde_json::{json, Value};

/// Pure preview. Deliberately not a DownloadSource: any automatic fallback
/// would leak a pasted link to another provider and could enqueue a job.
pub(super) fn preview(input: Value) -> ServiceReply {
    use crate::providers::x::{self, InvalidBatch};
    // Do not echo the input, a pasted token or an unknown field in errors.
    let invalid = |next: Value| {
        ServiceReply::error(json!({
            "status":"error","code":"invalid_arguments","error_kind":"invalid_request",
            "message":"Invalid X link batch","next":next
        }))
    };
    let Ok(args) = serde_json::from_value::<XPreflightArgs>(input) else {
        return invalid(json!({"action":"check_schema"}));
    };
    let preview = match x::preflight(&args.links, args.post_read_budget_microusd) {
        Ok(preview) => preview,
        Err(InvalidBatch::Size) => return invalid(json!({"action":"provide_1_to_100_links"})),
        Err(InvalidBatch::InvalidLink { index }) => {
            return invalid(json!({"action":"correct_link","index":index}))
        }
    };
    ServiceReply::success(json!({
        "status":"offline_preview",
        "provider":"x",
        "references":preview.references,
        "post_ids":preview.post_ids,
        "post_read_estimate_microusd":preview.post_read_estimate_microusd,
        "rate_checked":x::RATE_CHECKED,
        "budget":preview.budget,
        "access":"BLOCKED",
        "reasons":["no_authorized_x_transport","no_trusted_spend_grant","usage_rights_not_cleared"],
        "blocked_uses":["post_lookup","author_timeline","download","local_retention","training","external_analysis","modelscope_backup","redistribution"]
    }))
}

#[cfg(test)]
mod tests {
    use crate::agent::operation_schema;
    use crate::agent::tests::{fixture, service};
    use serde_json::json;

    #[test]
    fn x_preflight_and_invalid_submit_never_enqueue_even_with_a_high_limit() {
        let (f, _, _) = fixture();
        let agent = service(&f, true);
        let counts = || {
            f.repo
                .connection
                .query_row(
                    "SELECT (SELECT count(*) FROM agent_downloads),
                        (SELECT count(*) FROM ingest_jobs),
                        (SELECT count(*) FROM collections)",
                    [],
                    |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                        ))
                    },
                )
                .unwrap()
        };
        let before = counts();
        let op = "download_x_preflight";
        let schema = operation_schema(op).unwrap();
        assert_eq!(schema["additionalProperties"], false);
        assert_eq!(schema["properties"]["links"]["maxItems"], 100);
        for _ in 0..2 {
            let reply = agent.execute(
                op,
                json!({
                    "links":["https://x.com/i/status/1"],
                    "post_read_budget_microusd": u32::MAX
                }),
            );
            assert!(!reply.is_error);
            assert_eq!(reply.metadata["access"], "BLOCKED");
            assert_eq!(reply.metadata["budget"], "total_cost_unknown");
            assert!(reply.metadata["blocked_uses"]
                .as_array()
                .unwrap()
                .contains(&json!("training")));
        }
        let bad = agent.execute(
            op,
            json!({"links":["https://x.com/a/status/1","https://untrusted.invalid/?token=private"]}),
        );
        assert!(bad.is_error);
        assert_eq!(bad.metadata["next"]["index"], 1);
        assert!(!bad.metadata.to_string().contains("private"));
        let denied = agent.execute(
            "download_submit",
            json!({"source":"x","request_id":"x-blocked","collection_id":f.collection}),
        );
        assert!(denied.is_error);
        assert_eq!(counts(), before);
    }
}

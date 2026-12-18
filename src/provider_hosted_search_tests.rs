//! Hosted web search is opt-in, default closed, and limited to providers with
//! a supported bridge.

use super::*;
use clap::Parser;
use serde_json::json;

fn model(provider_type: &str, api_style: &str) -> AnyModel {
    let config: Config = serde_json::from_value(json!({
        "custom_providers":{"hosted":{"provider_type":provider_type,"base_url":"http://127.0.0.1:9","api_style":api_style}}
    }))
    .unwrap();
    create_client("hosted", Some("fake"), config.custom_providers_map(), None)
        .unwrap()
        .completion_model("m")
}

fn cfg(hosted: Option<bool>) -> Config {
    Config {
        hosted_web_search: hosted,
        ..Default::default()
    }
}

fn cli() -> Cli {
    Cli::parse_from(["mini-agent"])
}

#[test]
fn hosted_web_search_is_closed_by_default() {
    for m in [
        model("anthropic", "responses"),
        model("openai", "responses"),
    ] {
        for hosted in [None, Some(false)] {
            let out = with_hosted_web_search(&m, &cli(), &cfg(hosted), None);
            assert_eq!(out, None, "default must not add any hosted tool");
            assert!(!declares_hosted_web_search(out.as_ref()));
        }
    }
}

#[test]
fn hosted_web_search_bridges_anthropic_and_openai_responses_when_enabled() {
    let out = with_hosted_web_search(
        &model("anthropic", "responses"),
        &cli(),
        &cfg(Some(true)),
        None,
    );
    assert_eq!(
        out.as_ref().unwrap()["tools"][0]["type"],
        "web_search_20250305"
    );
    assert!(declares_hosted_web_search(out.as_ref()));
    let out = with_hosted_web_search(
        &model("openai", "responses"),
        &cli(),
        &cfg(Some(true)),
        None,
    );
    assert_eq!(
        out.as_ref().unwrap()["tools"],
        json!([{"type":"web_search"}])
    );
}

#[test]
fn hosted_web_search_keeps_user_params_and_never_duplicates() {
    let m = model("anthropic", "responses");
    let user = json!({"temperature":0.2,"tools":[{"type":"custom_thing"}]});
    let out = with_hosted_web_search(&m, &cli(), &cfg(Some(true)), Some(user)).unwrap();
    assert_eq!(out["temperature"], 0.2);
    assert_eq!(out["tools"].as_array().unwrap().len(), 2);
    let again = with_hosted_web_search(&m, &cli(), &cfg(Some(true)), Some(out.clone())).unwrap();
    assert_eq!(again, out);
}

#[test]
fn hosted_web_search_respects_off_deny_and_tool_selection() {
    let m = model("anthropic", "responses");
    let mut off = cfg(Some(true));
    off.web_search_provider = Some("off".into());
    assert_eq!(with_hosted_web_search(&m, &cli(), &off, None), None);
    let mut deny = cfg(Some(true));
    deny.permission_deny = Some([("web_search".to_string(), vec!["*".to_string()])].into());
    assert_eq!(with_hosted_web_search(&m, &cli(), &deny, None), None);
    let no_tools = Cli::parse_from(["mini-agent", "--no-tools"]);
    assert_eq!(
        with_hosted_web_search(&m, &no_tools, &cfg(Some(true)), None),
        None
    );
    let other = Cli::parse_from(["mini-agent", "--tools", "read"]);
    assert_eq!(
        with_hosted_web_search(&m, &other, &cfg(Some(true)), None),
        None
    );
}

#[test]
fn hosted_web_search_skips_providers_without_a_bridge() {
    let completions = model("openai", "completions");
    assert_eq!(
        with_hosted_web_search(&completions, &cli(), &cfg(Some(true)), None),
        None
    );
}

fn hosted_with(cfg: Config, cli: &Cli) -> Option<serde_json::Value> {
    with_hosted_web_search(&model("anthropic", "responses"), cli, &cfg, None)
}

#[test]
fn hosted_web_search_is_withheld_for_every_deny_shape() {
    let plain = cli();
    let mut string_deny = cfg(Some(true));
    string_deny.permission = Some(json!({"web_search": "deny"}));
    assert_eq!(hosted_with(string_deny, &plain), None);

    let mut granular = cfg(Some(true));
    granular.permission = Some(json!({"web_search": {"*": "deny"}}));
    assert_eq!(hosted_with(granular, &plain), None);

    // A partial (pattern) deny cannot be enforced provider-side: closed.
    let mut partial = cfg(Some(true));
    partial.permission = Some(json!({"web_search": {"*": "allow", "*.evil.test": "deny"}}));
    assert_eq!(hosted_with(partial, &plain), None);

    let mut regex = cfg(Some(true));
    regex.permission_regex = Some(json!({"web_search": {"^https://x": "deny"}}));
    assert_eq!(hosted_with(regex, &plain), None);

    let mut deny_patterns = cfg(Some(true));
    deny_patterns.permission_deny = Some(
        [(
            "web_search".to_string(),
            vec!["https://x.test/*".to_string()],
        )]
        .into(),
    );
    assert_eq!(hosted_with(deny_patterns, &plain), None);
}

#[test]
fn hosted_web_search_is_withheld_in_readonly_and_planwrite_modes() {
    let ro = Cli::parse_from(["mini-agent", "--read-only"]);
    assert_eq!(hosted_with(cfg(Some(true)), &ro), None);
    for mode in ["readonly", "planwrite"] {
        let mut c = cfg(Some(true));
        c.default_permission_mode = Some(mode.into());
        assert_eq!(hosted_with(c, &cli()), None, "{mode}");
    }
    // An explicit allow rule or a more permissive flag wins over the mode default.
    let mut allow = cfg(Some(true));
    allow.default_permission_mode = Some("readonly".into());
    allow.permission = Some(json!({"web_search": "allow"}));
    assert!(declares_hosted_web_search(
        hosted_with(allow, &cli()).as_ref()
    ));
}

#[test]
fn hosted_web_search_stays_available_under_allow_ask_and_standard_modes() {
    let plain = cli();
    for rule in [json!("allow"), json!("ask"), json!({"*": "ask"})] {
        let mut c = cfg(Some(true));
        c.permission = Some(json!({"web_search": rule}));
        assert!(declares_hosted_web_search(hosted_with(c, &plain).as_ref()));
    }
    let mut guarded = cfg(Some(true));
    guarded.default_permission_mode = Some("guarded".into());
    assert!(declares_hosted_web_search(
        hosted_with(guarded, &plain).as_ref()
    ));
}

fn tool_for(provider: &str, cfg: Config) -> Option<serde_json::Value> {
    with_hosted_web_search(&model(provider, "responses"), &cli(), &cfg, None)
        .map(|body| body["tools"][0].clone())
}

#[test]
fn hosted_web_search_defaults_are_unchanged() {
    assert_eq!(
        tool_for("anthropic", cfg(Some(true))).unwrap(),
        json!({"type":"web_search_20250305","name":"web_search","max_uses":5})
    );
    assert_eq!(
        tool_for("openai", cfg(Some(true))).unwrap(),
        json!({"type":"web_search"})
    );
}

#[test]
fn hosted_web_search_maps_domain_filters_and_max_uses() {
    let mut allow = cfg(Some(true));
    allow.hosted_web_search_allowed_domains =
        Some(vec!["https://Docs.RS/".into(), "a.example".into()]);
    allow.hosted_web_search_max_uses = Some(2);
    assert_eq!(
        tool_for("anthropic", allow.clone()).unwrap(),
        json!({"type":"web_search_20250305","name":"web_search","max_uses":2,
               "allowed_domains":["docs.rs","a.example"]})
    );
    assert_eq!(
        tool_for("openai", allow).unwrap(),
        json!({"type":"web_search","filters":{"allowed_domains":["docs.rs","a.example"]}})
    );
    let mut block = cfg(Some(true));
    block.hosted_web_search_blocked_domains = Some(vec!["bad.example".into()]);
    assert_eq!(
        tool_for("anthropic", block).unwrap()["blocked_domains"],
        json!(["bad.example"])
    );
}

#[test]
fn hosted_web_search_fails_closed_on_unenforceable_or_invalid_filters() {
    // OpenAI has no block filter: withheld rather than unfiltered.
    let mut block = cfg(Some(true));
    block.hosted_web_search_blocked_domains = Some(vec!["bad.example".into()]);
    assert_eq!(tool_for("openai", block), None);
    let mut both = cfg(Some(true));
    both.hosted_web_search_allowed_domains = Some(vec!["a.example".into()]);
    both.hosted_web_search_blocked_domains = Some(vec!["b.example".into()]);
    assert_eq!(tool_for("anthropic", both), None);
    let mut bad = cfg(Some(true));
    bad.hosted_web_search_allowed_domains = Some(vec!["not a domain".into()]);
    assert_eq!(tool_for("anthropic", bad), None);
    for uses in [0, 51] {
        let mut c = cfg(Some(true));
        c.hosted_web_search_max_uses = Some(uses);
        assert_eq!(tool_for("anthropic", c), None);
    }
    // Filters never open the capability on their own.
    let mut closed = cfg(None);
    closed.hosted_web_search_allowed_domains = Some(vec!["a.example".into()]);
    assert_eq!(tool_for("anthropic", closed), None);
}

// mini-agent-cq3om: invalid filter configuration is a config-load error, not a
// silently withheld tool.
#[test]
fn invalid_hosted_search_config_is_rejected_at_config_load() {
    use crate::config::load::validate_extra_body;
    let mut both = cfg(Some(true));
    both.hosted_web_search_allowed_domains = Some(vec!["a.example".into()]);
    both.hosted_web_search_blocked_domains = Some(vec!["b.example".into()]);
    let error = validate_extra_body(&mut both).unwrap_err();
    assert!(error.contains("not both"), "{error}");
    let mut bad_domain = cfg(Some(true));
    bad_domain.hosted_web_search_allowed_domains = Some(vec!["not a domain".into()]);
    assert!(validate_extra_body(&mut bad_domain).is_err());
    for uses in [0, 51] {
        let mut c = cfg(Some(true));
        c.hosted_web_search_max_uses = Some(uses);
        let error = validate_extra_body(&mut c).unwrap_err();
        assert!(error.contains("hosted-web-search-max-uses"), "{error}");
    }
    // Valid values and unset keys stay accepted.
    let mut ok = cfg(Some(true));
    ok.hosted_web_search_allowed_domains = Some(vec!["docs.rs".into()]);
    ok.hosted_web_search_max_uses = Some(50);
    assert!(validate_extra_body(&mut ok).unwrap().is_empty());
    assert!(validate_extra_body(&mut cfg(None)).unwrap().is_empty());
}

#[test]
fn openai_responses_block_list_is_a_visible_startup_warning() {
    use crate::config::load::validate_extra_body;
    let mut c: Config = serde_json::from_value(json!({
        "provider": "hosted",
        "hosted_web_search": true,
        "hosted_web_search_blocked_domains": ["bad.example"],
        "custom_providers": {"hosted": {"provider_type":"openai","base_url":"http://127.0.0.1:9","api_style":"responses"}}
    }))
    .unwrap();
    let warnings = validate_extra_body(&mut c).unwrap();
    assert!(
        warnings
            .iter()
            .any(|w| w.contains("hosted-web-search-blocked-domains")),
        "{warnings:?}"
    );
    // The same block-list on Anthropic is supported: no notice.
    let mut anthropic: Config = serde_json::from_value(json!({
        "provider": "hosted",
        "hosted_web_search": true,
        "hosted_web_search_blocked_domains": ["bad.example"],
        "custom_providers": {"hosted": {"provider_type":"anthropic","base_url":"http://127.0.0.1:9"}}
    }))
    .unwrap();
    assert!(validate_extra_body(&mut anthropic).unwrap().is_empty());
}

// mini-agent-zoea5: the per-1,000 search price is validated at config load and
// is authority-sensitive (a project must not be able to zero the fee).
#[test]
fn hosted_search_cost_rate_is_validated_and_needs_project_trust() {
    use crate::config::load::validate_extra_body;
    for rate in [-1.0, f64::NAN, f64::INFINITY, 100_000.5] {
        let mut c = cfg(Some(true));
        c.hosted_web_search_cost_per_1k = Some(rate);
        let error = validate_extra_body(&mut c).unwrap_err();
        assert!(error.contains("hosted-web-search-cost-per-1k"), "{error}");
    }
    for rate in [0.0, 10.0, 25.5, 100_000.0] {
        let mut c = cfg(Some(true));
        c.hosted_web_search_cost_per_1k = Some(rate);
        validate_extra_body(&mut c).unwrap();
    }
    // Back to the default so concurrent cost tests keep the documented price.
    validate_extra_body(&mut cfg(None)).unwrap();
    assert_eq!(crate::pricing::hosted_search_usd_per_1k(), 10.0);
    let parsed: Config =
        serde_json::from_value(json!({"hosted-web-search-cost-per-1k": 7.5})).unwrap();
    assert_eq!(parsed.hosted_web_search_cost_per_1k, Some(7.5));
    let snake: Config =
        serde_json::from_value(json!({"hosted_web_search_cost_per_1k": 2.0})).unwrap();
    assert_eq!(snake.hosted_web_search_cost_per_1k, Some(2.0));
}

#[tokio::test]
async fn openai_responses_optional_arguments_work_on_the_wire() {
    use crate::agent::tools::{ask_user::AskUserTool, grep::GrepTool, read::ReadTool};
    use crate::tests::support::loopback_http::asynchronous::{accept_request, bind, respond};
    use futures::StreamExt;
    use rig::completion::{AssistantContent, CompletionModel, ToolDefinition};
    use rig::streaming::StreamedAssistantContent;
    use rig::tool::ToolDyn;

    let root = crate::tests::OwnedTestDirectory::new("responses-optional");
    let marker = "responses optional fixture marker";
    std::fs::write(
        root.path().join("sample.txt"),
        format!("{marker}\nsecond line\n"),
    )
    .unwrap();
    let new_read = || ReadTool::new(None, None, None, 100).with_workspace(root.path());
    let grep = GrepTool::new(None, None, 100).with_workspace(root.path());
    let question = AskUserTool::new(None, Default::default());
    // Retain coverage of schemas containing oneOf, as in the reported client.
    let legacy_question = json!({
        "type":"object",
        "properties":{"question":{"type":"string"}, "questions":{"type":"array"}},
        "oneOf":[{"required":["question"]},{"required":["questions"]}]
    });
    let hosted = json!({"type":"web_search","search_context_size":"low"});

    for streaming in [false, true] {
        let read = new_read();
        let definitions: Vec<_> = [&read as &dyn ToolDyn, &grep, &question]
            .into_iter()
            .map(|tool| ToolDefinition {
                name: tool.name(),
                description: tool.description(),
                parameters: tool.parameters(),
            })
            .collect();
        let (listener, base_url) = bind().await;
        let config: Config = serde_json::from_value(json!({
            "custom_providers":{"responses-fixture":{
                "provider_type":"openai",
                "base_url":format!("{base_url}/v1"),
                "api_style":"responses"
            }}
        }))
        .unwrap();
        let client = create_client(
            "responses-fixture",
            Some("fake"),
            config.custom_providers_map(),
            None,
        )
        .unwrap();
        let AnyModel::OpenAI(OpenAiModel::Responses(model)) = client.completion_model("gpt-test")
        else {
            panic!("expected the production Responses model");
        };
        let request = model
            .completion_request("Read and search the sample file")
            .tools(definitions.clone())
            .additional_params(json!({"tools":[hosted, {
                "type":"function","name":"legacy_question","parameters":legacy_question
            }]}))
            .build();

        let serve = async {
            let (mut socket, request) = accept_request(&listener).await;
            assert_eq!(
                request.head.lines().next(),
                Some("POST /v1/responses HTTP/1.1")
            );
            let wire = request.json();
            assert_eq!(wire["stream"].as_bool().unwrap_or(false), streaming);
            let tools = wire["tools"].as_array().unwrap();
            let function = |name: &str| tools.iter().find(|tool| tool["name"] == name).unwrap();
            for definition in &definitions {
                let tool = function(&definition.name);
                assert_eq!(tool["strict"], false, "{tool}");
                assert_eq!(tool["parameters"], definition.parameters);
            }
            assert_eq!(function("legacy_question")["strict"], false);
            assert_eq!(function("legacy_question")["parameters"], legacy_question);
            assert_eq!(
                tools.iter().find(|tool| tool["type"] == "web_search"),
                Some(&hosted)
            );

            // The fixture emits required-only arguments after verifying that the wire
            // schema explicitly opts out of the gateway's strict normalization.
            assert_eq!(function("read")["parameters"]["required"], json!(["path"]));
            assert_eq!(
                function("grep")["parameters"]["required"],
                json!(["pattern"])
            );
            let calls = [
                ("read", json!({"path":"sample.txt"})),
                ("grep", json!({"pattern":marker})),
            ]
            .into_iter()
            .enumerate()
            .map(|(index, (name, args))| {
                json!({
                    "type":"function_call","id":format!("fc_{index}"),
                    "call_id":format!("call_{index}"),"name":name,
                    "arguments":args.to_string(),"status":"completed"
                })
            })
            .collect::<Vec<_>>();
            let response = json!({
                "id":"resp_fixture","object":"response","created_at":0,
                "status":"completed","model":"gpt-test","output":calls
            });
            let (kind, body) = if streaming {
                let mut sse = String::new();
                for (index, item) in calls.iter().enumerate() {
                    sse.push_str(&format!(
                        "data: {}\n\n",
                        json!({
                            "type":"response.output_item.done","output_index":index,
                            "sequence_number":index,"item":item
                        })
                    ));
                }
                sse.push_str(&format!("data: {}\n\n", json!({
                    "type":"response.completed","sequence_number":calls.len(),"response":response
                })));
                ("text/event-stream", sse)
            } else {
                ("application/json", response.to_string())
            };
            respond(&mut socket, "200 OK", kind, &body).await;
        };
        let receive = async {
            if streaming {
                let mut response = CompletionModel::stream(&model, request).await.unwrap();
                let mut calls = Vec::new();
                while let Some(event) = response.next().await {
                    if let StreamedAssistantContent::ToolCall { tool_call, .. } = event.unwrap() {
                        calls.push(tool_call);
                    }
                }
                calls
            } else {
                model
                    .completion(request)
                    .await
                    .unwrap()
                    .choice
                    .into_iter()
                    .filter_map(|content| match content {
                        AssistantContent::ToolCall(tool_call) => Some(tool_call),
                        _ => None,
                    })
                    .collect()
            }
        };
        let (_, calls) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(serve, receive)
        })
        .await
        .unwrap();
        assert_eq!(calls.len(), 2);
        for (call, tool) in calls.into_iter().zip([&read as &dyn ToolDyn, &grep]) {
            assert_eq!(call.function.name, tool.name());
            let output = tool
                .call(call.function.arguments.to_string())
                .await
                .unwrap();
            assert!(output.contains(marker), "{output}");
        }
    }

    let read = new_read();
    for args in [
        json!({"path":"sample.txt","offset":1,"limit":1}),
        json!({"path":"sample.txt","character_offset":1,"character_limit":marker.len()}),
    ] {
        let output = ToolDyn::call(&read, args.to_string()).await.unwrap();
        assert!(output.contains(marker), "{output}");
        assert!(!output.contains("second line"), "{output}");
    }
    let mixed = json!({"path":"sample.txt","offset":1,"character_offset":1});
    let error = ToolDyn::call(&read, mixed.to_string()).await.unwrap_err();
    assert!(
        error
            .to_string()
            .contains("cannot combine with line offset/limit")
    );
}

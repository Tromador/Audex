//! `/both` leaves the TUI as one `thread/both` request, and never steers a running turn.

use super::user_message_submission::TurnStartSettings;
use super::user_message_submission::UserMessageSubmissionFailure;
use super::*;
use crate::app_command::CloudSubmissionIntent;
use codex_app_server_protocol::JSONRPCErrorError;
use pretty_assertions::assert_eq;

#[tokio::test]
async fn one_request_carries_the_question_for_both_reviewers_only_when_idle() {
    let (client, mut commands, _events) =
        codex_app_server_client::CloudClient::channel(/*capacity*/ 1);
    let mut session = AppServerSession::new(
        crate::backend_id::BackendId::new(),
        AppServerClient::Cloud(client),
        ThreadParamsMode::Cloud,
    );
    let thread = ThreadId::new();
    let input = vec![UserInput::Text {
        text: "/both --model m Is it safe?".into(),
        text_elements: Vec::new(),
    }];
    let op = crate::app_command::AppCommand::user_turn(
        "user",
        CloudSubmissionIntent::UseKnownTurn,
        "message".into(),
        /*selected_cloud_threads*/ Vec::new(),
        input.clone(),
        std::path::PathBuf::from("/"),
        AskForApproval::Never,
        /*active_permission_profile*/ None,
        "codex-model".into(),
        /*effort*/ None,
        /*summary*/ None,
        /*service_tier*/ None,
        /*final_output_json_schema*/ None,
        /*collaboration_mode*/ None,
    );
    let claude = crate::both::ClaudeRoute {
        message: "Is it safe?".into(),
        model: Some("m".into()),
        audit: Some("run".into()),
    };
    let settings = || TurnStartSettings {
        approval_policy: None,
        approvals_reviewer: None,
        permissions: TurnPermissionsOverride::Preserve,
    };

    let mut active = Some("running".to_string());
    let busy = session
        .submit_user_message(
            thread,
            &op,
            CloudSubmissionIntent::UseKnownTurn,
            &mut active,
            /*additional_context*/ None,
            Some(claude.clone()),
            |_| Ok(None),
            settings,
        )
        .await;
    assert!(matches!(
        busy,
        Err(UserMessageSubmissionFailure::Preflight(message)) if message.contains("idle")
    ));
    assert!(commands.try_recv().is_err());

    let mut active = None;
    let (sent, params) = tokio::join!(
        session.submit_user_message(
            thread,
            &op,
            CloudSubmissionIntent::UseKnownTurn,
            &mut active,
            /*additional_context*/ None,
            Some(claude),
            |_| Ok(None),
            settings,
        ),
        async {
            let command = commands.recv().await.expect("one request");
            let codex_app_server_client::CloudOperation::Request(request) = command.operation
            else {
                panic!("expected a request")
            };
            let ClientRequest::ThreadBoth { params, .. } = *request else {
                panic!("expected thread/both")
            };
            command
                .response
                .send(Ok(Err(JSONRPCErrorError {
                    code: JSONRPC_INVALID_PARAMS,
                    data: None,
                    message: "stop after recording request".into(),
                })))
                .unwrap();
            params
        }
    );
    assert!(sent.is_err());
    assert_eq!(params.turn.thread_id, thread.to_string());
    assert_eq!(params.turn.input, input);
    assert_eq!(
        (
            params.claude_message.as_str(),
            params.claude_model.as_deref(),
            params.claude_audit.as_deref(),
        ),
        ("Is it safe?", Some("m"), Some("run"))
    );
    assert!(commands.try_recv().is_err());
}

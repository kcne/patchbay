//! What a `StopFailure` payload says ended a turn: Claude Code runs that hook,
//! and no `Stop`, when an API error does.

use serde_json::Value;

/// What gets a session past the API error that ended its turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Recovery {
    /// A usage limit: nothing until it resets.
    Limit,
    /// Only the person can fix it: sign-in, the account, the model, the request.
    Person,
    /// It may pass: the session can be told to continue.
    Retry,
}

/// One API error that ended a turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    pub recovery: Recovery,
    /// The error's code and Claude Code's line about it, for the person.
    pub said: String,
}

/// What `payload`, a `StopFailure` hook's, says happened. A code Patchbay
/// doesn't know may pass, so it is retried.
pub fn api_error(payload: &Value) -> ApiError {
    let code = payload["error"].as_str().unwrap_or("unknown");
    let recovery = match code {
        "rate_limit" => Recovery::Limit,
        "authentication_failed"
        | "oauth_org_not_allowed"
        | "account_on_hold"
        | "billing_error"
        | "invalid_request"
        | "model_not_found"
        | "cloud_credential_error" => Recovery::Person,
        _ => Recovery::Retry,
    };
    let said = match payload["last_assistant_message"].as_str() {
        Some(line) => format!("{code}: {line}"),
        None => code.to_string(),
    };
    ApiError { recovery, said }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn only_a_usage_limit_waits_for_a_reset() {
        let told = api_error(&json!({"error": "rate_limit"}));

        assert_eq!(told.recovery, Recovery::Limit);
    }

    #[test]
    fn an_error_of_the_persons_to_fix_is_not_retried() {
        for code in [
            "authentication_failed",
            "oauth_org_not_allowed",
            "account_on_hold",
            "billing_error",
            "invalid_request",
            "model_not_found",
            "cloud_credential_error",
        ] {
            let told = api_error(&json!({"error": code}));

            assert_eq!(told.recovery, Recovery::Person, "{code}");
        }
    }

    #[test]
    fn a_passing_or_unknown_error_is_retried() {
        for payload in [
            json!({"error": "server_error"}),
            json!({"error": "max_output_tokens"}),
            json!({"error": "unknown"}),
            json!({"error": "a_code_of_tomorrow"}),
            json!({}),
        ] {
            let told = api_error(&payload);

            assert_eq!(told.recovery, Recovery::Retry, "{payload}");
        }
    }

    #[test]
    fn the_person_is_told_the_code_and_claude_codes_line() {
        let payload = json!({
            "error": "billing_error",
            "last_assistant_message": "API Error: Credit balance is too low",
        });

        let told = api_error(&payload);

        assert_eq!(
            told.said,
            "billing_error: API Error: Credit balance is too low"
        );
    }
}

//! OpenAI API key backend (billed to the key's organisation).

use crate::responses::{self, Format};
use crate::{AiError, AiProvider, AiResult, Answer, Request};

/// Used when no model is configured. Any Responses-capable model works.
pub const DEFAULT_MODEL: &str = "gpt-5-mini";

pub struct ApiKeyProvider {
    key: String,
    model: String,
    agent: ureq::Agent,
}

impl ApiKeyProvider {
    pub fn new(key: &str, model: &str) -> Result<Self, String> {
        let key = key.trim();
        if key.is_empty() {
            return Err("OpenAI API key is empty".into());
        }
        let model = if model.trim().is_empty() { DEFAULT_MODEL } else { model.trim() };
        Ok(Self { key: key.into(), model: model.into(), agent: responses::agent() })
    }
}

impl ApiKeyProvider {
    fn body(&self, request: &Request, format: Format) -> serde_json::Value {
        responses::body(&self.model, request, false, format)
    }
}

/// Retry as plain text when the model can't enforce the requested schema.
fn retry_as_text(request: &Request, e: &AiError) -> bool {
    request.schema.is_some() && responses::schema_unsupported(e)
}

fn key_rejected(e: AiError) -> AiError {
    match e {
        AiError::SignIn(_) => {
            AiError::SignIn("OpenAI rejected the API key. Check it in Settings".into())
        }
        e => e,
    }
}

impl AiProvider for ApiKeyProvider {
    fn label(&self) -> String {
        "OpenAI API key".into()
    }

    fn complete(&self, request: &Request) -> AiResult<Answer> {
        let send =
            |format| responses::send(&self.agent, &self.key, &self.body(request, format), false);
        let text = match send(Format::Schema) {
            Err(e) if retry_as_text(request, &e) => send(Format::Text),
            other => other,
        }
        .map_err(key_rejected)?;
        Ok(Answer { text, via: self.label() })
    }

    #[cfg(target_family = "wasm")]
    fn complete_async<'a>(
        &'a self,
        request: &'a Request,
    ) -> crate::LocalFuture<'a, AiResult<Answer>> {
        Box::pin(async move {
            let send = |format| responses::send_web(&self.key, self.body(request, format));
            let text = match send(Format::Schema).await {
                Err(e) if retry_as_text(request, &e) => send(Format::Text).await,
                other => other,
            }
            .map_err(key_rejected)?;
            Ok(Answer { text, via: self.label() })
        })
    }
}

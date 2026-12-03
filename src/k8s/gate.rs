//! Write mode, checked when a request is sent rather than when its dialog opened.
//!
//! The UI asks for write mode before a write, but a dialog, a dry run or a file picker can
//! sit between that check and the request; turning write mode off meanwhile must still stop
//! it. Every request of the UI's clients passes through [`WriteGate`], which refuses what
//! changes the cluster (or opens a shell in it) while write mode is off, or always on a
//! context set read-only in Settings → Contexts. The agents' clients have no gate: their own
//! rules decide, write mode is the UI's (the MCP server refuses their writes to a read-only
//! context itself).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

pub use recouvrance_core::gate::*;

/// Why a write (or a shell) on `context` from the window is refused now, if it is: the
/// context is read-only, whatever write mode says, or write mode is off.
pub fn refusal(context: &str) -> Option<String> {
    if crate::settings::is_read_only(context) {
        return Some(read_only_refusal(context));
    }
    (!ui_writes()).then(|| WRITES_OFF.to_string())
}

/// The gate of one context's client: its read-only setting is read for each write.
#[derive(Clone)]
pub struct WriteGateLayer {
    pub context: Arc<str>,
}

impl<S> tower::Layer<S> for WriteGateLayer {
    type Service = WriteGate<S>;

    fn layer(&self, inner: S) -> Self::Service {
        WriteGate { inner, context: self.context.clone() }
    }
}

#[derive(Clone)]
pub struct WriteGate<S> {
    inner: S,
    context: Arc<str>,
}

impl<S, B, R> tower::Service<http::Request<B>> for WriteGate<S>
where
    S: tower::Service<http::Request<B>, Response = http::Response<R>>,
    S::Future: Send + 'static,
    S::Error: Into<tower::BoxError>,
{
    type Response = S::Response;
    type Error = tower::BoxError;
    type Future = Pin<Box<dyn Future<Output = Result<S::Response, tower::BoxError>> + Send>>;

    fn poll_ready(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        self.inner.poll_ready(cx).map_err(Into::into)
    }

    fn call(&mut self, req: http::Request<B>) -> Self::Future {
        let uri = req.uri();
        // Reads never look at the settings: only a write pays for the check.
        if needs_writes(req.method(), uri.path(), uri.query().unwrap_or_default())
            && let Some(why) = refusal(&self.context)
        {
            return Box::pin(async move { Err(why.into()) });
        }
        let fut = self.inner.call(req);
        Box::pin(async move { fut.await.map_err(Into::into) })
    }
}

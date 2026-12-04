//! A fake API server for tests of the calls a write makes: it answers each request as the
//! test says and keeps every request (method, path, query, content type and body), so a test
//! can check what reached the API server: a dry run, a uid pin, a cascade, a field manager.

use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use http_body_util::{BodyExt as _, Full};
use serde_json::{Value, json};

/// One request as the API server got it.
#[derive(Clone, Debug)]
pub struct Asked {
    pub method: String,
    pub path: String,
    /// The query string, still encoded.
    pub query: String,
    pub content_type: String,
    /// The JSON body; Null when there is none.
    pub body: Value,
}

impl Asked {
    pub fn is(&self, method: &str, path: &str) -> bool {
        self.method == method && self.path == path
    }

    /// Whether the query has `key=value` (both as encoded).
    pub fn has(&self, pair: &str) -> bool {
        self.query.split('&').any(|p| p == pair)
    }
}

/// How the fake answers a request: the request, and how many requests with the same method
/// and path it got so far, this one included (1 for the first).
type Answer = dyn Fn(&Asked, usize) -> (u16, Value) + Send + Sync;

#[derive(Clone)]
pub struct FakeApi {
    asked: Arc<Mutex<Vec<Asked>>>,
    answer: Arc<Answer>,
}

impl FakeApi {
    pub fn new(answer: impl Fn(&Asked, usize) -> (u16, Value) + Send + Sync + 'static) -> Self {
        Self { asked: Arc::default(), answer: Arc::new(answer) }
    }

    pub fn client(&self) -> kube::Client {
        kube::Client::new(self.clone(), "default")
    }

    /// Every request so far, in order.
    pub fn asked(&self) -> Vec<Asked> {
        self.asked.lock().unwrap().clone()
    }

    /// The requests with this method, in order.
    pub fn asked_by(&self, method: &str) -> Vec<Asked> {
        self.asked().into_iter().filter(|a| a.method == method).collect()
    }
}

/// The API server's answer to a request it refused (or that failed), with this code.
pub fn status(code: u16, message: &str) -> Value {
    json!({"kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure", "message": message,
        "reason": "Fake", "code": code})
}

/// The API server's answer to a delete that went through.
pub fn success() -> Value {
    json!({"kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Success", "code": 200})
}

impl tower::Service<http::Request<kube::client::Body>> for FakeApi {
    type Response = http::Response<Full<Bytes>>;
    type Error = Infallible;
    type Future = Pin<Box<dyn Future<Output = Result<Self::Response, Infallible>> + Send>>;

    fn poll_ready(&mut self, _: &mut std::task::Context<'_>) -> std::task::Poll<Result<(), Infallible>> {
        std::task::Poll::Ready(Ok(()))
    }

    fn call(&mut self, req: http::Request<kube::client::Body>) -> Self::Future {
        let this = self.clone();
        Box::pin(async move {
            let (parts, body) = req.into_parts();
            let bytes = body.collect().await.map(http_body_util::Collected::to_bytes).unwrap_or_default();
            let asked = Asked {
                method: parts.method.to_string(),
                path: parts.uri.path().to_string(),
                query: parts.uri.query().unwrap_or_default().to_string(),
                content_type: parts
                    .headers
                    .get(http::header::CONTENT_TYPE)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or_default()
                    .to_string(),
                body: serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            };
            let n = {
                let mut all = this.asked.lock().unwrap();
                all.push(asked.clone());
                all.iter().filter(|a| a.method == asked.method && a.path == asked.path).count()
            };
            let (code, value) = (this.answer)(&asked, n);
            let response = http::Response::builder()
                .status(code)
                .header(http::header::CONTENT_TYPE, "application/json")
                .body(Full::new(Bytes::from(value.to_string())))
                .unwrap();
            Ok(response)
        })
    }
}

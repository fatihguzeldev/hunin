use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;
use std::thread;
use tiny_http::{Header, Method, Request, Response, Server};
use uuid::Uuid;

const REQUEST_LIMIT: usize = 8 * 1024 * 1024;

struct Workspace<'a> {
    project: &'a Path,
    host: String,
    bearer: String,
}

fn header(request: &Request, name: &'static str, expected: &str) -> bool {
    let mut values = request.headers().iter().filter(|h| h.field.equiv(name));
    values.next().is_some_and(|h| h.value.as_str() == expected) && values.next().is_none()
}

fn respond(request: Request, code: u16, mime: &str, body: &str) {
    let mut response = Response::from_string(body).with_status_code(code);
    for (name, value) in [
        ("Content-Type", mime),
        ("Cache-Control", "no-store"),
        (
            "Content-Security-Policy",
            "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'",
        ),
        ("Referrer-Policy", "no-referrer"),
        ("X-Content-Type-Options", "nosniff"),
        ("Cross-Origin-Resource-Policy", "same-origin"),
    ] {
        response.add_header(Header::from_bytes(name, value).unwrap());
    }
    let _ = request.respond(response);
}

impl Workspace<'_> {
    fn authorized(&self, request: &Request) -> bool {
        header(request, "Host", &self.host)
            && header(request, "Origin", &format!("http://{}", self.host))
            && header(request, "Authorization", &self.bearer)
            && header(request, "Content-Type", "application/json")
    }

    fn invoke(&self, request: &mut Request) -> Result<Value> {
        let len = request.body_length().context("expected content length")?;
        ensure!(len <= REQUEST_LIMIT, "request exceeds 8 MiB");
        let mut bytes = vec![0; len];
        request.as_reader().read_exact(&mut bytes)?;
        let mut body: Value = serde_json::from_slice(&bytes)?;
        let input = body.get_mut("input").context("missing input")?.take();
        let op = body["operation"].as_str().context("missing operation")?;
        if op == "catalog" {
            return Ok(json!({"operations":hunin_app::catalog(),"project":self.project}));
        }
        ensure!(input.is_object(), "expected input object");
        hunin_app::run(self.project, op, input)
    }

    fn handle(&self, mut request: Request) {
        if !header(&request, "Host", &self.host) {
            return respond(request, 403, "text/plain", "invalid host");
        }
        match (request.method(), request.url()) {
            (&Method::Get, "/") => respond(
                request,
                200,
                "text/html; charset=utf-8",
                include_str!("index.html"),
            ),
            (&Method::Get, "/style.css") => respond(
                request,
                200,
                "text/css; charset=utf-8",
                include_str!("style.css"),
            ),
            (&Method::Get, "/workspace.js") => respond(
                request,
                200,
                "text/javascript; charset=utf-8",
                include_str!("workspace.js"),
            ),
            (&Method::Get, "/charts.js") => respond(
                request,
                200,
                "text/javascript; charset=utf-8",
                include_str!("charts.js"),
            ),
            (&Method::Post, "/api") if self.authorized(&request) => {
                let (code, body) = match self.invoke(&mut request) {
                    Ok(value) => (200, value),
                    Err(error) => (400, json!({"error":format!("{error:#}")})),
                };
                respond(request, code, "application/json", &body.to_string());
            }
            _ => respond(request, 403, "text/plain", "forbidden"),
        }
    }
}

pub fn serve(project: &Path) -> Result<()> {
    let server = Server::http("127.0.0.1:0").map_err(anyhow::Error::from_boxed)?;
    let token = Uuid::new_v4();
    let workspace = Workspace {
        project,
        host: server.server_addr().to_string(),
        bearer: format!("Bearer {token}"),
    };
    println!("http://{}/#{token}", workspace.host);
    eprintln!(
        "the private link grants access to {}. keep it local. press ctrl-c to close the interface",
        project.display()
    );
    thread::scope(|scope| {
        for _ in 0..8 {
            scope.spawn(|| {
                for request in server.incoming_requests() {
                    workspace.handle(request);
                }
            });
        }
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tiny_http::TestRequest;

    #[test]
    fn require_host_origin_and_secret() {
        let workspace = Workspace {
            project: Path::new("."),
            host: "127.0.0.1:5000".into(),
            bearer: "Bearer test".into(),
        };
        let make = |host, origin, bearer| {
            TestRequest::new()
                .with_method(Method::Post)
                .with_path("/api")
                .with_header(Header::from_bytes("Host", host).unwrap())
                .with_header(Header::from_bytes("Origin", origin).unwrap())
                .with_header(Header::from_bytes("Authorization", bearer).unwrap())
                .with_header(Header::from_bytes("Content-Type", "application/json").unwrap())
                .into()
        };
        let host = "127.0.0.1:5000";
        let origin = "http://127.0.0.1:5000";
        assert!(workspace.authorized(&make(host, origin, "Bearer test")));
        assert!(!workspace.authorized(&make(host, "https://example.com", "Bearer test")));
        assert!(!workspace.authorized(&make(host, origin, "Bearer wrong")));
        assert!(!workspace.authorized(&make("localhost:5000", origin, "Bearer test")));
    }
}

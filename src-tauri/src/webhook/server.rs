//! Servidor HTTP mínimo do webhook: `POST /webhook`, assinatura, limite de
//! corpo e deduplicação pelo id da entrega. Atende Bitbucket e GitHub no mesmo caminho; os
//! cabeçalhos dizem de qual veio.
//!
//! A porta é pública e sem autenticação até a assinatura: cabeçalho e corpo têm prazo, o número
//! de conexões abertas tem teto e só as chamadas a `/webhook` vão para o log.

use std::collections::{HashSet, VecDeque};
use std::convert::Infallible;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use http_body_util::{BodyExt, Full, Limited};
use hyper::body::{Bytes, Incoming};
use hyper::service::service_fn;
use hyper::{HeaderMap, Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use tokio::net::TcpListener;
use tokio::sync::Semaphore;
use tokio::sync::mpsc::UnboundedSender;

use super::event::{self, Event};
use super::signature;
use crate::hosting::Kind;

const MAX_BODY: usize = 1024 * 1024;
const MAX_SEEN: usize = 1000;
/// Tamanho máximo guardado do id da entrega (os dois provedores mandam um UUID de 36).
const MAX_UUID: usize = 128;
/// Pausa depois de um erro no `accept` (ex.: acabaram os descritores), para não girar em falso.
const ACCEPT_BACKOFF: Duration = Duration::from_millis(100);

/// Prazos e teto de conexões. Os testes usam prazos curtos.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// Prazo para chegar o cabeçalho inteiro.
    pub header_read: Duration,
    /// Prazo para chegar o corpo inteiro.
    pub body_read: Duration,
    /// Conexões abertas ao mesmo tempo; a que passa disso é fechada na hora.
    pub max_conns: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits { header_read: Duration::from_secs(10), body_read: Duration::from_secs(15), max_conns: 64 }
    }
}

#[derive(Default)]
struct Seen {
    set: HashSet<String>,
    order: VecDeque<String>,
}

impl Seen {
    /// Registra o id; `false` se ele já estava (reenvio). Checar e gravar sob a mesma trava faz
    /// dois reenvios simultâneos não passarem os dois.
    fn first_time(&mut self, id: String) -> bool {
        if !self.set.insert(id.clone()) {
            return false;
        }
        self.order.push_back(id);
        while self.order.len() > MAX_SEEN {
            if let Some(old) = self.order.pop_front() {
                self.set.remove(&old);
            }
        }
        true
    }
}

struct Shared {
    secret: Vec<u8>,
    tx: UnboundedSender<Event>,
    seen: Mutex<Seen>,
    body_read: Duration,
}

fn reply(status: StatusCode) -> Response<Full<Bytes>> {
    Response::builder()
        .status(status)
        .header("connection", "close")
        .body(Full::new(Bytes::new()))
        .expect("resposta válida")
}

/// De qual provedor veio a chamada e os cabeçalhos dele.
struct Origin {
    kind: Kind,
    event: &'static str,
    signature: &'static str,
    delivery: &'static str,
}

impl Origin {
    fn of(h: &HeaderMap) -> Origin {
        if h.contains_key("x-github-event") {
            Origin { kind: Kind::Github, event: "x-github-event", signature: "x-hub-signature-256", delivery: "x-github-delivery" }
        } else {
            Origin { kind: Kind::Bitbucket, event: "x-event-key", signature: "x-hub-signature", delivery: "x-request-uuid" }
        }
    }
}

fn header(h: &HeaderMap, name: &str) -> Option<String> {
    h.get(name).and_then(|v| v.to_str().ok()).map(str::to_owned)
}

async fn handle(sh: Arc<Shared>, req: Request<Incoming>) -> Result<Response<Full<Bytes>>, Infallible> {
    let method = req.method().clone();
    let path = req.uri().path().to_string();
    let from = Origin::of(req.headers());
    let key = header(req.headers(), from.event).unwrap_or_default();
    let status = process(&sh, req, &method, &path, &from, &key).await;
    // Só método, caminho, status e evento: nunca segredo nem assinatura. Outro caminho (varredura
    // da internet) não vai para o log, para ele não encher.
    if path == "/webhook" {
        let key: String = key.chars().take(64).filter(|c| !c.is_control()).collect();
        eprintln!("webhook: {method} {path} -> {} ({key})", status.as_u16());
    }
    Ok(reply(status))
}

async fn process(
    sh: &Shared,
    req: Request<Incoming>,
    method: &Method,
    path: &str,
    from: &Origin,
    key: &str,
) -> StatusCode {
    if path != "/webhook" {
        return StatusCode::NOT_FOUND;
    }
    if method != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED;
    }
    let sig = header(req.headers(), from.signature);
    let uuid = header(req.headers(), from.delivery).map(|u| u.chars().take(MAX_UUID).collect::<String>());
    let too_big = req
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok())
        .is_some_and(|n| n > MAX_BODY);
    if too_big {
        return StatusCode::PAYLOAD_TOO_LARGE;
    }
    let collected = tokio::time::timeout(sh.body_read, Limited::new(req.into_body(), MAX_BODY).collect()).await;
    let body = match collected {
        Err(_) => return StatusCode::REQUEST_TIMEOUT,
        Ok(Ok(b)) => b.to_bytes(),
        Ok(Err(e)) if e.downcast_ref::<http_body_util::LengthLimitError>().is_some() => {
            return StatusCode::PAYLOAD_TOO_LARGE
        }
        Ok(Err(_)) => return StatusCode::BAD_REQUEST,
    };
    if !signature::verify(&sh.secret, &body, sig.as_deref()) {
        return StatusCode::UNAUTHORIZED;
    }
    let Ok(ev) = event::parse(from.kind, key, &body) else {
        return StatusCode::BAD_REQUEST;
    };
    // só chamada assinada e legível entra no conjunto dos já vistos
    // comentário tem a própria marca de respondido, no banco: se o chat recusou antes de começar, o
    // reenvio do mesmo evento pelo provedor ainda vale
    if let Some(id) = uuid.filter(|_| !matches!(ev, Some(Event::Comment(_)))) {
        if !sh.seen.lock().unwrap_or_else(|e| e.into_inner()).first_time(id) {
            return StatusCode::OK;
        }
    }
    if let Some(ev) = ev {
        let _ = sh.tx.send(ev);
    }
    StatusCode::OK
}

/// Atende conexões até `stop` completar. Conexões abertas não são aguardadas.
pub async fn serve(
    listener: TcpListener,
    secret: Vec<u8>,
    tx: UnboundedSender<Event>,
    stop: impl Future<Output = ()>,
) {
    serve_with(listener, secret, tx, stop, Limits::default()).await
}

/// `serve` com os prazos e o teto de conexões dados.
pub async fn serve_with(
    listener: TcpListener,
    secret: Vec<u8>,
    tx: UnboundedSender<Event>,
    stop: impl Future<Output = ()>,
    limits: Limits,
) {
    let sh = Arc::new(Shared {
        secret,
        tx,
        seen: Mutex::new(Seen::default()),
        body_read: limits.body_read,
    });
    let conns = Arc::new(Semaphore::new(limits.max_conns.max(1)));
    tokio::pin!(stop);
    loop {
        tokio::select! {
            _ = &mut stop => return,
            acc = listener.accept() => {
                let stream = match acc {
                    Ok((stream, _)) => stream,
                    Err(_) => {
                        tokio::time::sleep(ACCEPT_BACKOFF).await;
                        continue;
                    }
                };
                // acima do teto, a conexão nova fecha na hora (o drop do stream)
                let Ok(slot) = conns.clone().try_acquire_owned() else { continue };
                let sh = sh.clone();
                tokio::spawn(async move {
                    let svc = service_fn(move |req| handle(sh.clone(), req));
                    let _ = hyper::server::conn::http1::Builder::new()
                        .timer(TokioTimer::new())
                        .header_read_timeout(limits.header_read)
                        .serve_connection(TokioIo::new(stream), svc)
                        .await;
                    drop(slot);
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hmac::{Hmac, KeyInit, Mac};
    use sha2::Sha256;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    use tokio::sync::{mpsc, oneshot};

    const SECRET: &[u8] = b"segredo";

    fn sign(body: &[u8]) -> String {
        let mut m = Hmac::<Sha256>::new_from_slice(SECRET).unwrap();
        m.update(body);
        let hex: String = m.finalize().into_bytes().iter().map(|b| format!("{b:02x}")).collect();
        format!("sha256={hex}")
    }

    struct Srv {
        addr: std::net::SocketAddr,
        rx: mpsc::UnboundedReceiver<Event>,
        _stop: oneshot::Sender<()>,
    }

    async fn start() -> Srv {
        start_with(Limits::default()).await
    }

    async fn start_with(limits: Limits) -> Srv {
        let l = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        let (tx, rx) = mpsc::unbounded_channel();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        tokio::spawn(serve_with(
            l,
            SECRET.to_vec(),
            tx,
            async {
                let _ = stop_rx.await;
            },
            limits,
        ));
        Srv { addr, rx, _stop: stop_tx }
    }

    fn short() -> Limits {
        Limits { header_read: Duration::from_millis(300), body_read: Duration::from_millis(300), max_conns: 64 }
    }

    /// Lê até o servidor fechar; devolve o tempo que levou e o que chegou.
    async fn until_closed(s: &mut TcpStream) -> (Duration, String) {
        let t0 = std::time::Instant::now();
        let mut out = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), s.read_to_end(&mut out)).await;
        (t0.elapsed(), String::from_utf8_lossy(&out).into_owned())
    }

    #[tokio::test]
    async fn corpo_chunked_maior_que_1mb_413() {
        let srv = start().await;
        let mut s = TcpStream::connect(srv.addr).await.unwrap();
        let head = "POST /webhook HTTP/1.1\r\nHost: x\r\nConnection: close\r\nTransfer-Encoding: chunked\r\nX-Event-Key: pullrequest:created\r\nX-Hub-Signature: sha256=00\r\n\r\n";
        s.write_all(head.as_bytes()).await.unwrap();
        let chunk = vec![b'a'; 64 * 1024];
        for _ in 0..17 {
            if s.write_all(format!("{:x}\r\n", chunk.len()).as_bytes()).await.is_err() {
                break;
            }
            let _ = s.write_all(&chunk).await;
            let _ = s.write_all(b"\r\n").await;
        }
        let _ = s.write_all(b"0\r\n\r\n").await;
        let (_, text) = until_closed(&mut s).await;
        assert!(text.starts_with("HTTP/1.1 413"), "{text}");
    }

    #[tokio::test]
    async fn assinatura_errada_com_uuid_nao_marca_o_uuid() {
        let mut srv = start().await;
        let b = pr_body();
        let bad = [
            ("X-Event-Key", "pullrequest:created".to_string()),
            ("X-Hub-Signature", "sha256=00".to_string()),
            ("X-Request-UUID", "u-2".to_string()),
        ];
        assert_eq!(http(srv.addr, "POST", "/webhook", &bad, &b).await, 401);
        // a entrega de verdade com o mesmo uuid ainda entra
        assert_eq!(post(&srv, "pullrequest:created", &b, Some("u-2")).await, 200);
        assert!(srv.rx.try_recv().is_ok());
    }

    #[tokio::test]
    async fn uuid_comprido_e_cortado_e_ainda_deduplica() {
        let mut srv = start().await;
        let b = pr_body();
        let long = "u".repeat(5000);
        assert_eq!(post(&srv, "pullrequest:created", &b, Some(&long)).await, 200);
        assert_eq!(post(&srv, "pullrequest:created", &b, Some(&long)).await, 200);
        assert!(srv.rx.try_recv().is_ok());
        assert!(srv.rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn conexao_parada_no_cabecalho_e_fechada() {
        let srv = start_with(short()).await;
        let mut s = TcpStream::connect(srv.addr).await.unwrap();
        s.write_all(b"POST /webhook HTTP/1.1\r\nHost: x\r\n").await.unwrap();
        let (took, _) = until_closed(&mut s).await;
        assert!(took < Duration::from_secs(2), "fechou em {took:?}");
    }

    #[tokio::test]
    async fn conexao_parada_no_corpo_e_fechada() {
        let mut srv = start_with(short()).await;
        let mut s = TcpStream::connect(srv.addr).await.unwrap();
        let head = "POST /webhook HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: 100\r\nX-Event-Key: pullrequest:created\r\n\r\n{";
        s.write_all(head.as_bytes()).await.unwrap();
        let (took, text) = until_closed(&mut s).await;
        assert!(took < Duration::from_secs(2), "fechou em {took:?}");
        assert!(text.starts_with("HTTP/1.1 408"), "{text}");
        assert!(srv.rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn conexoes_acima_do_teto_fecham_na_hora() {
        let limits = Limits { header_read: Duration::from_secs(30), body_read: Duration::from_secs(30), max_conns: 1 };
        let srv = start_with(limits).await;
        // a primeira ocupa a única vaga, parada no meio do cabeçalho
        let mut first = TcpStream::connect(srv.addr).await.unwrap();
        first.write_all(b"POST /webhook HTTP/1.1\r\n").await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut second = TcpStream::connect(srv.addr).await.unwrap();
        let (took, text) = until_closed(&mut second).await;
        assert!(took < Duration::from_secs(1) && text.is_empty(), "{took:?} {text}");
        drop(first);
        // liberada a vaga, volta a atender
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(http(srv.addr, "POST", "/outro", &[], b"{}").await, 404);
    }

    async fn http(addr: std::net::SocketAddr, method: &str, path: &str, headers: &[(&str, String)], body: &[u8]) -> u16 {
        let mut s = TcpStream::connect(addr).await.unwrap();
        let mut req = format!("{method} {path} HTTP/1.1\r\nHost: x\r\nConnection: close\r\nContent-Length: {}\r\n", body.len());
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        let _ = s.write_all(req.as_bytes()).await;
        let _ = s.write_all(body).await;
        let mut out = Vec::new();
        let _ = s.read_to_end(&mut out).await;
        let text = String::from_utf8_lossy(&out);
        text.split_whitespace().nth(1).and_then(|c| c.parse().ok()).unwrap_or(0)
    }

    fn pr_body() -> Vec<u8> {
        serde_json::json!({
            "pullrequest": {
                "id": 7, "title": "T", "state": "OPEN", "draft": false,
                "source": {"branch": {"name": "PROJ-1"}, "commit": {"hash": "abc123"}},
            },
            "repository": {"full_name": "acme/acme-back"},
        })
        .to_string()
        .into_bytes()
    }

    async fn post(srv: &Srv, key: &str, body: &[u8], uuid: Option<&str>) -> u16 {
        let mut h = vec![("X-Event-Key", key.to_string()), ("X-Hub-Signature", sign(body))];
        if let Some(u) = uuid {
            h.push(("X-Request-UUID", u.to_string()));
        }
        http(srv.addr, "POST", "/webhook", &h, body).await
    }

    #[tokio::test]
    async fn post_valido_responde_200_e_enfileira() {
        let mut srv = start().await;
        assert_eq!(post(&srv, "pullrequest:created", &pr_body(), None).await, 200);
        assert!(matches!(srv.rx.try_recv(), Ok(Event::PrChanged(_))));
    }

    #[tokio::test]
    async fn assinatura_errada_401_sem_enfileirar() {
        let mut srv = start().await;
        let b = pr_body();
        let h = [("X-Event-Key", "pullrequest:created".to_string()), ("X-Hub-Signature", "sha256=00".to_string())];
        assert_eq!(http(srv.addr, "POST", "/webhook", &h, &b).await, 401);
        assert_eq!(http(srv.addr, "POST", "/webhook", &[], &b).await, 401);
        assert!(srv.rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn caminho_errado_404() {
        let srv = start().await;
        assert_eq!(http(srv.addr, "POST", "/outro", &[], b"{}").await, 404);
    }

    #[tokio::test]
    async fn metodo_errado_405() {
        let srv = start().await;
        assert_eq!(http(srv.addr, "GET", "/webhook", &[], b"").await, 405);
    }

    #[tokio::test]
    async fn corpo_maior_que_1mb_413() {
        let srv = start().await;
        let big = vec![b'a'; MAX_BODY + 1];
        assert_eq!(post(&srv, "pullrequest:created", &big, None).await, 413);
    }

    #[tokio::test]
    async fn json_invalido_400() {
        let mut srv = start().await;
        assert_eq!(post(&srv, "pullrequest:created", b"{nao e json", None).await, 400);
        assert!(srv.rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn evento_desconhecido_200_sem_enfileirar() {
        let mut srv = start().await;
        assert_eq!(post(&srv, "repo:push", &pr_body(), None).await, 200);
        assert!(srv.rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn mesmo_request_uuid_so_enfileira_uma_vez() {
        let mut srv = start().await;
        let b = pr_body();
        assert_eq!(post(&srv, "pullrequest:created", &b, Some("u-1")).await, 200);
        assert_eq!(post(&srv, "pullrequest:created", &b, Some("u-1")).await, 200);
        assert!(srv.rx.try_recv().is_ok());
        assert!(srv.rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn github_com_os_cabecalhos_dele() {
        let mut srv = start().await;
        let body = br#"{"action":"opened","repository":{"full_name":"acme/app"},"pull_request":{"number":7,"title":"t","state":"open","head":{"ref":"b","sha":"abc"}}}"#;
        let ask = |sig: (&'static str, String)| [("X-GitHub-Event", "pull_request".to_string()), ("X-GitHub-Delivery", "d-1".to_string()), sig];
        // assinatura no cabeçalho antigo (sha1/Bitbucket) não vale para o GitHub
        assert_eq!(http(srv.addr, "POST", "/webhook", &ask(("X-Hub-Signature", sign(body))), body).await, 401);
        assert_eq!(http(srv.addr, "POST", "/webhook", &ask(("X-Hub-Signature-256", sign(body))), body).await, 200);
        assert_eq!(srv.rx.recv().await.unwrap().repo().label(7), "acme/app#7");
        // reenvio da mesma entrega
        assert_eq!(http(srv.addr, "POST", "/webhook", &ask(("X-Hub-Signature-256", sign(body))), body).await, 200);
        assert!(srv.rx.try_recv().is_err());
    }
}

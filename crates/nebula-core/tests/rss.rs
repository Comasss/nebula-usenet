// SPDX-License-Identifier: AGPL-3.0-only
// Nebula Usenet, Copyright (C) 2026 Genis. Additional terms (AGPL section 7) in NOTICE.

//! La descarga automática por RSS contra un indexador simulado: lo que no se consigue a la primera, lo que
//! sale entre dos consultas y lo que pasa si se va quien las ha pedido.
mod common;

use common::*;
use nebula_core::config::{IndexerConfig, RssFeed, RssRule};
use nebula_core::rss;
use std::sync::atomic::AtomicUsize;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// El estado del RSS es uno por programa: estas pruebas van de una en una.
static ONE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Un indexador que da `items` (título y fecha, de más nuevo a más viejo) y el mismo NZB para todos.
#[derive(Default)]
struct Indexer {
    items: Mutex<Vec<(String, u64)>>,
    nzb: String,
    /// Peticiones del NZB que contesta con un 429 antes de darlo.
    refuse: AtomicUsize,
    asked: Mutex<Vec<String>>,
    slow_ms: u64,
}

impl Indexer {
    async fn start(self) -> (Arc<Self>, u16) {
        let me = Arc::new(self);
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = l.local_addr().unwrap().port();
        let server = me.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut s, _)) = l.accept().await else { continue };
                let me = server.clone();
                tokio::spawn(async move {
                    let mut b = vec![0u8; 8192];
                    let n = s.read(&mut b).await.unwrap_or(0);
                    let target = String::from_utf8_lossy(&b[..n]).split_whitespace().nth(1).unwrap_or("").to_string();
                    let (code, body) = me.answer(&target, port).await;
                    let _ = s.write_all(format!("HTTP/1.1 {code}\r\nContent-Type: application/xml\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
                });
            }
        });
        (me, port)
    }

    async fn answer(&self, target: &str, port: u16) -> (&'static str, String) {
        self.asked.lock().unwrap().push(target.to_string());
        if target.starts_with("/get") {
            if self.refuse.load(SeqCst) > 0 {
                self.refuse.fetch_sub(1, SeqCst);
                return ("429 Too Many Requests", "espera un poco".into());
            }
            return ("200 OK", self.nzb.clone());
        }
        tokio::time::sleep(Duration::from_millis(self.slow_ms)).await;
        let param = |k: &str| target.split(['?', '&']).find_map(|p| p.strip_prefix(&format!("{k}="))).and_then(|v| v.parse::<usize>().ok());
        let items = self.items.lock().unwrap();
        let mut xml = String::from("<?xml version=\"1.0\"?><rss version=\"2.0\"><channel>");
        for (title, at) in items.iter().skip(param("offset").unwrap_or(0)).take(param("limit").unwrap_or(100).min(100)) {
            let date = chrono_date(*at);
            xml.push_str(&format!("<item><title>{title}</title><guid>{title}</guid><link>http://127.0.0.1:{port}/get/{title}.nzb</link><pubDate>{date}</pubDate></item>"));
        }
        ("200 OK", xml + "</channel></rss>")
    }

    fn grabs(&self) -> usize {
        self.asked.lock().unwrap().iter().filter(|t| t.starts_with("/get")).count()
    }
}

fn chrono_date(at: u64) -> String {
    let out = std::time::UNIX_EPOCH + Duration::from_secs(at);
    httpdate(out)
}

/// «Thu, 24 Dec 2026 10:00:00 GMT».
fn httpdate(t: std::time::SystemTime) -> String {
    let secs = t.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let (days, rest) = ((secs / 86_400) as i64, secs % 86_400);
    let z = days + 719_468;
    let (era, doe) = (z.div_euclid(146_097), z.rem_euclid(146_097));
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let months = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    format!("{:02} {} {} {:02}:{:02}:{:02} GMT", d, months[(m - 1) as usize], yoe + era * 400 + (m <= 2) as i64, rest / 3600, rest / 60 % 60, rest % 60)
}

fn rule(feed: &str) -> RssRule {
    RssRule { id: format!("regla-{feed}"), name: "Series".into(), must: "serie".into(), feeds: vec![feed.into()], only_new: false, ..Default::default() }
}

fn loose_feed(id: &str, port: u16) -> RssFeed {
    RssFeed { id: id.into(), name: id.into(), url: format!("http://127.0.0.1:{port}/feed"), enabled: true, ..Default::default() }
}

/// El indexador contesta 429: se vuelve a intentar más tarde, y se coge.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_temporary_failure_is_retried() {
    let _one = ONE.lock().await;
    let dir = Dir::new();
    let (srv, cfg) = server("a").await;
    let post = Post::new(&[("Serie.S01E01.mkv".into(), noise(200_000))], PART);
    srv.publish(&post);
    let now = nebula_core::util::now_secs();
    let ix = Indexer { items: Mutex::new(vec![("Serie.S01E01.1080p-GRP".into(), now - 60)]), nzb: post.nzb.clone(), refuse: AtomicUsize::new(1), ..Default::default() };
    let (ix, port) = ix.start().await;
    // Con la cola en pausa también se coge: espera su turno.
    let e = engine(&dir, vec![cfg], |s| {
        s.rss_feeds = vec![loose_feed("f429", port)];
        s.rss_rules = vec![rule("f429")];
    });
    e.set_paused(true);
    let r = rss::run(&e, false).await.unwrap();
    assert_eq!((r.feeds, r.grabbed, r.errors), (1, 0, 1));
    let log = rss::status(&e).log;
    assert!(!log[0].ok && log[0].error.as_deref().unwrap().contains("5 min"), "{:?}", log[0]);
    // Aún no le toca: ni se pide otra vez ni se consulta el feed.
    assert_eq!(rss::run(&e, false).await.unwrap().feeds, 0);
    assert_eq!(ix.grabs(), 1);
    // «Comprobar ahora» no espera.
    let r = rss::run(&e, true).await.unwrap();
    assert_eq!((r.grabbed, r.errors, ix.grabs()), (1, 0, 2));
    assert_eq!(e.st.lock().jobs.len(), 1);
    // En el registro queda una sola línea, la buena; y no se coge dos veces.
    assert_eq!(rss::status(&e).log.iter().filter(|c| c.rule_id == "regla-f429").map(|c| c.ok).collect::<Vec<_>>(), [true]);
    assert_eq!(rss::run(&e, true).await.unwrap().grabbed, 0);
    e.set_paused(false);
    assert_eq!(finished(&e, 30).await.status, "completed");
}

/// Se corta la petición de «Comprobar ahora» (se cierra la pestaña): acaba igual y no bloquea la siguiente.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cut_request_does_not_block_the_rest() {
    let _one = ONE.lock().await;
    let dir = Dir::new();
    let post = Post::new(&[("Serie.S01E02.mkv".into(), noise(200_000))], PART);
    let now = nebula_core::util::now_secs();
    let ix = Indexer { items: Mutex::new(vec![("Serie.S01E02.1080p-GRP".into(), now - 60)]), nzb: post.nzb, slow_ms: 800, ..Default::default() };
    let (_, port) = ix.start().await;
    let e = engine(&dir, vec![], |s| {
        s.rss_feeds = vec![loose_feed("flento", port)];
        s.rss_rules = vec![rule("flento")];
    });
    assert!(tokio::time::timeout(Duration::from_millis(200), rss::run(&e, true)).await.is_err());
    assert!(rss::run(&e, true).await.is_err(), "sigue en marcha");
    until("que acabe", 10, || e.st.lock().jobs.len() == 1).await;
    until("que quede libre", 5, || !rss::status(&e).busy).await;
    assert_eq!(rss::run(&e, true).await.unwrap().feeds, 1);
}

/// Entre dos consultas salen más de 100: se piden las páginas que hagan falta, y solo de las categorías que
/// quieren las reglas.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catches_up_after_a_while_without_checking() {
    let _one = ONE.lock().await;
    let dir = Dir::new();
    let post = Post::new(&[("Serie.S01E03.mkv".into(), noise(200_000))], PART);
    let now = nebula_core::util::now_secs();
    let old: Vec<(String, u64)> = (0..100).map(|i| (format!("Otra.cosa.{i}"), now - 90_000 - i * 60)).collect();
    let (ix, port) = Indexer { items: Mutex::new(old.clone()), nzb: post.nzb, ..Default::default() }.start().await;
    let e = engine(&dir, vec![], |s| {
        s.feature_indexers = true;
        s.indexers = vec![IndexerConfig { id: "i1".into(), name: "Idx".into(), url: format!("http://127.0.0.1:{port}"), ..Default::default() }];
        s.rss_rules = vec![RssRule { categories: String::new(), ..rule("ix-i1") }];
    });
    assert_eq!(rss::run(&e, true).await.unwrap().grabbed, 0);
    assert_eq!(ix.asked.lock().unwrap().len(), 1);
    // Un día después hay 250 más, y la que se quiere es de las primeras.
    let mut items: Vec<(String, u64)> = (0..250).map(|i| (format!("Relleno.{i}"), now - 60 - i * 60)).collect();
    items[230].0 = "Serie.S01E03.1080p-GRP".into();
    items.extend(old);
    *ix.items.lock().unwrap() = items;
    ix.asked.lock().unwrap().clear();
    assert_eq!(rss::run(&e, true).await.unwrap().grabbed, 1);
    let pages: Vec<String> = ix.asked.lock().unwrap().iter().filter(|t| t.starts_with("/api")).cloned().collect();
    assert_eq!(pages.len(), 3, "{pages:?}");
    // Con todas las reglas pidiendo categorías concretas, se le dice al indexador.
    let mut s = e.settings.read().clone();
    s.rss_rules[0].categories = "5040, 5045".into();
    e.apply_settings(s).unwrap();
    ix.asked.lock().unwrap().clear();
    rss::run(&e, true).await.unwrap();
    let asked = ix.asked.lock().unwrap().clone();
    assert!(asked.len() == 1 && asked[0].contains("cat=5040%2C5045"), "{asked:?}");
}

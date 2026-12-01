//! Minimal async Redis (RESP2) client — just enough for the shared job queue
//! (`LPUSH` / `BRPOP` / `PUBLISH` / `SUBSCRIBE` / `HSET`) with zero extra dependencies.
//! Plain TCP only (`redis://`); put TLS (`rediss://`) behind stunnel or a private network.

use std::future::Future;
use std::io;
use std::pin::Pin;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Simple(String),
    Error(String),
    Int(i64),
    Bulk(Option<Vec<u8>>),
    Array(Option<Vec<Reply>>),
}

impl Reply {
    pub fn as_string(&self) -> Option<String> {
        match self {
            Reply::Simple(s) => Some(s.clone()),
            Reply::Bulk(Some(b)) => Some(String::from_utf8_lossy(b).to_string()),
            Reply::Int(i) => Some(i.to_string()),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RedisUrl {
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<String>,
    pub db: i64,
}

pub fn parse_redis_url(url: &str) -> Result<RedisUrl, String> {
    let rest = url
        .trim()
        .strip_prefix("redis://")
        .ok_or_else(|| "REDIS_URL must start with redis:// (TLS rediss:// is not supported natively)".to_string())?;
    let (auth, hostpart) = match rest.rsplit_once('@') {
        Some((a, h)) => (Some(a), h),
        None => (None, rest),
    };
    let (hostport, db) = match hostpart.split_once('/') {
        Some((hp, d)) => (hp, if d.is_empty() { 0 } else { d.parse::<i64>().map_err(|_| format!("Invalid Redis DB index: {d}"))? }),
        None => (hostpart, 0),
    };
    let (host, port) = match hostport.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().map_err(|_| format!("Invalid Redis port: {p}"))?),
        None => (hostport.to_string(), 6379),
    };
    if host.is_empty() {
        return Err("REDIS_URL is missing a host".into());
    }
    let (username, password) = match auth {
        Some(a) => match a.split_once(':') {
            Some((u, p)) => ((!u.is_empty()).then(|| u.to_string()), (!p.is_empty()).then(|| p.to_string())),
            None => (None, (!a.is_empty()).then(|| a.to_string())),
        },
        None => (None, None),
    };
    Ok(RedisUrl { host, port, username, password, db })
}

pub fn encode_command(args: &[&[u8]]) -> Vec<u8> {
    let mut out = format!("*{}\r\n", args.len()).into_bytes();
    for a in args {
        out.extend_from_slice(format!("${}\r\n", a.len()).as_bytes());
        out.extend_from_slice(a);
        out.extend_from_slice(b"\r\n");
    }
    out
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

pub fn read_reply<'a, R>(r: &'a mut R) -> Pin<Box<dyn Future<Output = io::Result<Reply>> + Send + 'a>>
where
    R: AsyncBufRead + Unpin + Send,
{
    Box::pin(async move {
        let mut line = String::new();
        let n = r.read_line(&mut line).await?;
        if n == 0 {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Redis connection closed"));
        }
        let line = line.trim_end_matches(['\r', '\n']);
        let (tag, body) = line.split_at(1.min(line.len()));
        match tag {
            "+" => Ok(Reply::Simple(body.to_string())),
            "-" => Ok(Reply::Error(body.to_string())),
            ":" => body.parse().map(Reply::Int).map_err(|_| bad("bad integer reply")),
            "$" => {
                let len: i64 = body.parse().map_err(|_| bad("bad bulk length"))?;
                if len < 0 {
                    return Ok(Reply::Bulk(None));
                }
                let mut buf = vec![0u8; len as usize + 2];
                r.read_exact(&mut buf).await?;
                buf.truncate(len as usize);
                Ok(Reply::Bulk(Some(buf)))
            }
            "*" => {
                let len: i64 = body.parse().map_err(|_| bad("bad array length"))?;
                if len < 0 {
                    return Ok(Reply::Array(None));
                }
                let mut items = Vec::with_capacity(len as usize);
                for _ in 0..len {
                    items.push(read_reply(r).await?);
                }
                Ok(Reply::Array(Some(items)))
            }
            _ => Err(bad("unknown RESP type")),
        }
    })
}

pub struct RedisConn {
    stream: BufReader<TcpStream>,
}

impl RedisConn {
    pub async fn connect(url: &str) -> Result<Self, String> {
        let cfg = parse_redis_url(url)?;
        let tcp = tokio::time::timeout(Duration::from_secs(5), TcpStream::connect((cfg.host.as_str(), cfg.port)))
            .await
            .map_err(|_| format!("Redis connect timeout ({}:{})", cfg.host, cfg.port))?
            .map_err(|e| format!("Redis connect failed: {e}"))?;
        let _ = tcp.set_nodelay(true);
        let mut c = RedisConn { stream: BufReader::new(tcp) };
        if let Some(pw) = &cfg.password {
            let r = match &cfg.username {
                Some(u) => c.cmd(&["AUTH", u, pw]).await?,
                None => c.cmd(&["AUTH", pw]).await?,
            };
            if let Reply::Error(e) = r {
                return Err(format!("Redis AUTH failed: {e}"));
            }
        }
        if cfg.db != 0
            && let Reply::Error(e) = c.cmd(&["SELECT", &cfg.db.to_string()]).await? {
                return Err(format!("Redis SELECT failed: {e}"));
            }
        Ok(c)
    }

    pub async fn send(&mut self, args: &[&str]) -> Result<(), String> {
        let raw: Vec<&[u8]> = args.iter().map(|a| a.as_bytes()).collect();
        self.stream.get_mut().write_all(&encode_command(&raw)).await.map_err(|e| e.to_string())
    }

    pub async fn read(&mut self) -> Result<Reply, String> {
        read_reply(&mut self.stream).await.map_err(|e| e.to_string())
    }

    pub async fn cmd(&mut self, args: &[&str]) -> Result<Reply, String> {
        self.send(args).await?;
        self.read().await
    }

    pub async fn ping(&mut self) -> Result<(), String> {
        match self.cmd(&["PING"]).await? {
            Reply::Simple(s) if s == "PONG" => Ok(()),
            other => Err(format!("Unexpected PING reply: {other:?}")),
        }
    }

    pub async fn lpush(&mut self, key: &str, value: &str) -> Result<(), String> {
        match self.cmd(&["LPUSH", key, value]).await? {
            Reply::Error(e) => Err(e),
            _ => Ok(()),
        }
    }

    /// Blocking pop with a timeout (seconds). Returns the popped value, if any.
    pub async fn brpop(&mut self, key: &str, timeout_secs: u64) -> Result<Option<String>, String> {
        match self.cmd(&["BRPOP", key, &timeout_secs.to_string()]).await? {
            Reply::Array(Some(items)) if items.len() == 2 => Ok(items[1].as_string()),
            Reply::Array(None) | Reply::Bulk(None) => Ok(None),
            Reply::Error(e) => Err(e),
            other => Err(format!("Unexpected BRPOP reply: {other:?}")),
        }
    }

    pub async fn publish(&mut self, channel: &str, msg: &str) -> Result<(), String> {
        match self.cmd(&["PUBLISH", channel, msg]).await? {
            Reply::Error(e) => Err(e),
            _ => Ok(()),
        }
    }

    pub async fn hset(&mut self, key: &str, field: &str, value: &str) -> Result<(), String> {
        match self.cmd(&["HSET", key, field, value]).await? {
            Reply::Error(e) => Err(e),
            _ => Ok(()),
        }
    }

    /// Switch this connection into pub/sub mode.
    pub async fn subscribe(&mut self, channel: &str) -> Result<(), String> {
        match self.cmd(&["SUBSCRIBE", channel]).await? {
            Reply::Array(Some(_)) => Ok(()),
            other => Err(format!("SUBSCRIBE failed: {other:?}")),
        }
    }

    /// Wait for the next pub/sub `message` payload.
    pub async fn next_message(&mut self) -> Result<String, String> {
        loop {
            if let Reply::Array(Some(items)) = self.read().await?
                && items.len() == 3 && items[0].as_string().as_deref() == Some("message")
                    && let Some(p) = items[2].as_string() {
                        return Ok(p);
                    }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;
    use tokio::net::TcpListener;

    #[test]
    fn parses_urls() {
        let u = parse_redis_url("redis://127.0.0.1:6379/2").unwrap();
        assert_eq!((u.host.as_str(), u.port, u.db), ("127.0.0.1", 6379, 2));
        let u = parse_redis_url("redis://:s3cret@redis.internal/0").unwrap();
        assert_eq!(u.password.as_deref(), Some("s3cret"));
        assert_eq!(u.port, 6379);
        let u = parse_redis_url("redis://worker:pw@10.0.0.5:7000").unwrap();
        assert_eq!(u.username.as_deref(), Some("worker"));
        assert!(parse_redis_url("rediss://x").is_err());
        assert!(parse_redis_url("redis://:6379").is_err());
    }

    #[test]
    fn encodes_commands() {
        assert_eq!(encode_command(&[b"LPUSH", b"q", b"hi"]), b"*3\r\n$5\r\nLPUSH\r\n$1\r\nq\r\n$2\r\nhi\r\n".to_vec());
    }

    #[tokio::test]
    async fn parses_all_reply_types() {
        let raw = b"+OK\r\n-ERR bad\r\n:42\r\n$5\r\nhello\r\n$-1\r\n*2\r\n$1\r\na\r\n:7\r\n*-1\r\n".to_vec();
        let mut r = BufReader::new(&raw[..]);
        assert_eq!(read_reply(&mut r).await.unwrap(), Reply::Simple("OK".into()));
        assert_eq!(read_reply(&mut r).await.unwrap(), Reply::Error("ERR bad".into()));
        assert_eq!(read_reply(&mut r).await.unwrap(), Reply::Int(42));
        assert_eq!(read_reply(&mut r).await.unwrap(), Reply::Bulk(Some(b"hello".to_vec())));
        assert_eq!(read_reply(&mut r).await.unwrap(), Reply::Bulk(None));
        assert_eq!(
            read_reply(&mut r).await.unwrap(),
            Reply::Array(Some(vec![Reply::Bulk(Some(b"a".to_vec())), Reply::Int(7)]))
        );
        assert_eq!(read_reply(&mut r).await.unwrap(), Reply::Array(None));
        assert!(read_reply(&mut r).await.is_err(), "EOF is an error");
    }

    #[tokio::test]
    async fn talks_to_a_fake_redis_server() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(async move {
            let (sock, _) = listener.accept().await.unwrap();
            let mut s = BufReader::new(sock);
            // LPUSH q job-1
            let req = read_reply(&mut s).await.unwrap();
            assert_eq!(
                req,
                Reply::Array(Some(vec![
                    Reply::Bulk(Some(b"LPUSH".to_vec())),
                    Reply::Bulk(Some(b"q".to_vec())),
                    Reply::Bulk(Some(b"job-1".to_vec()))
                ]))
            );
            s.get_mut().write_all(b":1\r\n").await.unwrap();
            // BRPOP q 1
            let _ = read_reply(&mut s).await.unwrap();
            s.get_mut().write_all(b"*2\r\n$1\r\nq\r\n$5\r\njob-1\r\n").await.unwrap();
        });
        let mut c = RedisConn::connect(&format!("redis://127.0.0.1:{port}")).await.unwrap();
        c.lpush("q", "job-1").await.unwrap();
        assert_eq!(c.brpop("q", 1).await.unwrap().as_deref(), Some("job-1"));
        server.await.unwrap();
    }
}

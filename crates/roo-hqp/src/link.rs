//! The TCP connection: one command at a time, with reports of the state in between.

use std::collections::VecDeque;
use std::time::Duration;

use anyhow::{anyhow, bail, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::xml::{escape, take_element, Element};
use crate::Track;

const MAX_MESSAGE_BYTES: usize = 8 * 1024 * 1024;
const QUICK: Duration = Duration::from_secs(10);
/// HQPlayer reads the file before it answers
const ADD: Duration = Duration::from_secs(30);

pub enum Failure {
    /// HQPlayer answered that it cannot do it
    Refused(String),
    /// The connection is of no use any more
    Lost(anyhow::Error),
}

impl From<anyhow::Error> for Failure {
    fn from(e: anyhow::Error) -> Self {
        Self::Lost(e)
    }
}

pub struct Link {
    stream: TcpStream,
    buffer: Vec<u8>,
    /// Reports that arrived while waiting for an answer
    pub reports: VecDeque<Element>,
}

impl Link {
    /// Connects and makes sure that HQPlayer is at the other end. Returns its product and version.
    pub async fn open(addr: &str) -> Result<(Self, String)> {
        let stream = timeout(Duration::from_secs(2), TcpStream::connect(addr)).await??;
        let _ = stream.set_nodelay(true);
        let mut link = Self { stream, buffer: Vec::new(), reports: VecDeque::new() };
        let info = match link.call("GetInfo", "<GetInfo/>").await {
            Ok(info) => info,
            Err(Failure::Refused(e)) => bail!("GetInfo: {e}"),
            Err(Failure::Lost(e)) => return Err(e),
        };
        let product = ["product", "version"].iter().filter_map(|a| info.attr(a)).collect::<Vec<_>>().join(" ");
        match link.call("Status", "<Status subscribe=\"1\"/>").await {
            Ok(status) => link.reports.push_back(status),
            Err(Failure::Refused(e)) => bail!("Status: {e}"),
            Err(Failure::Lost(e)) => return Err(e),
        }
        Ok((link, product))
    }

    /// The next message. Nothing is lost when this future is dropped halfway.
    pub async fn next(&mut self) -> Result<Element> {
        loop {
            if let Some(element) = take_element(&mut self.buffer) {
                return Ok(element);
            }
            if self.buffer.len() > MAX_MESSAGE_BYTES {
                bail!("message too long");
            }
            if self.stream.read_buf(&mut self.buffer).await? == 0 {
                bail!("connection closed");
            }
        }
    }

    pub async fn call(&mut self, name: &str, xml: &str) -> Result<Element, Failure> {
        let limit = if name == "PlaylistAdd" { ADD } else { QUICK };
        let answer = timeout(limit, async {
            let message = format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>{xml}\n");
            self.stream.write_all(message.as_bytes()).await?;
            loop {
                let element = self.next().await?;
                if element.name == name {
                    return Ok::<_, anyhow::Error>(element);
                }
                if element.name == "Status" {
                    self.reports.push_back(element);
                }
            }
        })
        .await
        // A late answer would be taken for the answer to the next command
        .map_err(|_| anyhow!("no answer to {name}"))??;
        if answer.attr("result").is_some_and(|r| r.eq_ignore_ascii_case("error")) {
            return Err(Failure::Refused(answer.text.trim().to_string()));
        }
        Ok(answer)
    }

    /// A command without anything but its name.
    pub async fn command(&mut self, name: &str) -> Result<Element, Failure> {
        self.call(name, &format!("<{name}/>")).await
    }

    /// Like `command`, where a refusal does not matter.
    pub async fn try_command(&mut self, name: &str) -> Result<()> {
        match self.command(name).await {
            Ok(_) => Ok(()),
            Err(Failure::Refused(e)) => {
                tracing::info!("[HQPlayer] {name} refused: {e}");
                Ok(())
            }
            Err(Failure::Lost(e)) => Err(e),
        }
    }

    /// Appends to the playlist. `queued="1"` must not be used, it can crash HQPlayer.
    pub async fn add(&mut self, track: &Track) -> Result<(), Failure> {
        let head = format!(
            "<PlaylistAdd uri=\"{}\" queued=\"0\" clear=\"0\" start=\"0\" freewheel=\"0\"",
            escape(track.path.strip_prefix(r"\\?\").unwrap_or(&track.path))
        );
        let xml = match &track.tags {
            Some(t) => format!(
                "{head}><metadata song=\"{}\" artist=\"{}\" album=\"{}\"/></PlaylistAdd>",
                escape(&t.song),
                escape(&t.artist),
                escape(&t.album)
            ),
            None => format!("{head}/>"),
        };
        self.call("PlaylistAdd", &xml).await.map(|_| ())
    }
}

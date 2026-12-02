//! Pure-Rust UPnP / DLNA MediaRenderer (`MediaRenderer:1`) receiver.
//!
//! Advertises rooPlayer on LAN via SSDP (`239.255.255.250:1900`), serves UPnP XML
//! descriptions and SOAP control actions (`/dlna-rx/*` hosted by `roo-streamer`),
//! and forwards incoming tracks/control commands to rooPlayer's active audio zone
//! with full `roo-dsp` upsampling / DSD modulation.

use crate::ssdp::list_local_ipv4_interfaces;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use socket2::{Domain, Protocol, Socket, Type};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

pub const DLNA_RX_UDN: &str = "uuid:rooplayer-dlna-rx-524f4f504c59";
pub const DLNA_RX_HTTP_PORT: u16 = 39840;
const SSDP_ADDR: Ipv4Addr = Ipv4Addr::new(239, 255, 255, 250);
const SSDP_PORT: u16 = 1900;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DlnaReceiverStatus {
    pub enabled: bool,
    pub running: bool,
    pub streaming: bool,
    pub friendly_name: String,
    pub local_ip: String,
    pub port: u16,
    pub udn: String,
    pub transport_state: String,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub volume: u32,
    pub session_id: u64,
}

impl Default for DlnaReceiverStatus {
    fn default() -> Self {
        Self {
            enabled: false,
            running: false,
            streaming: false,
            friendly_name: "rooPlayer".to_string(),
            local_ip: String::new(),
            port: DLNA_RX_HTTP_PORT,
            udn: DLNA_RX_UDN.to_string(),
            transport_state: "STOPPED".to_string(),
            title: String::new(),
            artist: String::new(),
            album: String::new(),
            volume: 100,
            session_id: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum DlnaReceiverEvent {
    State {
        status: DlnaReceiverStatus,
    },
    LoadTrack {
        #[serde(rename = "sessionId")]
        session_id: u64,
        uri: String,
        title: String,
        artist: String,
        album: String,
        #[serde(rename = "coverUrl")]
        cover_url: String,
        #[serde(rename = "durationSec")]
        duration_sec: f64,
    },
    QueueNext {
        uri: String,
        title: String,
        artist: String,
        album: String,
        #[serde(rename = "coverUrl")]
        cover_url: String,
    },
    Play {
        #[serde(rename = "sessionId")]
        session_id: u64,
    },
    Pause,
    Stop,
    Seek {
        seconds: f64,
    },
    Volume {
        volume: u32,
    },
    Mute {
        muted: bool,
    },
}

#[derive(Debug, Clone, Default)]
struct DlnaRxInternalMedia {
    current_uri: String,
    current_metadata: String,
    next_uri: String,
    title: String,
    artist: String,
    album: String,
    cover_url: String,
    position_sec: f64,
    duration_sec: f64,
    muted: bool,
}

#[derive(Clone)]
pub struct DlnaReceiverController {
    running: Arc<AtomicBool>,
    stop_flag: Arc<Mutex<Arc<AtomicBool>>>,
    session_seq: Arc<AtomicU64>,
    status: Arc<RwLock<DlnaReceiverStatus>>,
    media: Arc<RwLock<DlnaRxInternalMedia>>,
    event_cb: Arc<Mutex<Option<Arc<dyn Fn(DlnaReceiverEvent) + Send + Sync>>>>,
}

impl Default for DlnaReceiverController {
    fn default() -> Self {
        Self::new()
    }
}

impl DlnaReceiverController {
    pub fn new() -> Self {
        Self {
            running: Arc::new(AtomicBool::new(false)),
            stop_flag: Arc::new(Mutex::new(Arc::new(AtomicBool::new(false)))),
            session_seq: Arc::new(AtomicU64::new(0)),
            status: Arc::new(RwLock::new(DlnaReceiverStatus::default())),
            media: Arc::new(RwLock::new(DlnaRxInternalMedia::default())),
            event_cb: Arc::new(Mutex::new(None)),
        }
    }

    pub fn set_event_callback<F>(&self, cb: F)
    where
        F: Fn(DlnaReceiverEvent) + Send + Sync + 'static,
    {
        if let Ok(mut g) = self.event_cb.lock() {
            *g = Some(Arc::new(cb));
        }
    }

    fn emit(&self, ev: DlnaReceiverEvent) {
        if let Ok(g) = self.event_cb.lock() {
            if let Some(cb) = g.as_ref() {
                cb(ev);
            }
        }
    }

    pub fn status(&self) -> DlnaReceiverStatus {
        self.status.read().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn start(&self, friendly_name: Option<String>) -> Result<DlnaReceiverStatus> {
        if self.running.load(Ordering::SeqCst) {
            return Ok(self.status());
        }
        let name = friendly_name
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "rooPlayer".to_string());

        let local_ips = list_local_ipv4_interfaces();
        let primary_ip = local_ips
            .into_iter()
            .next()
            .unwrap_or_else(|| detect_primary_ipv4());

        let session_stop = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.stop_flag.lock() {
            let prev = std::mem::replace(&mut *guard, session_stop.clone());
            prev.store(true, Ordering::SeqCst);
        }
        self.running.store(true, Ordering::SeqCst);

        let st = {
            let mut w = self.status.write().unwrap();
            w.enabled = true;
            w.running = true;
            w.streaming = false;
            w.friendly_name = name.clone();
            w.local_ip = primary_ip.to_string();
            w.port = DLNA_RX_HTTP_PORT;
            w.udn = DLNA_RX_UDN.to_string();
            w.transport_state = "STOPPED".to_string();
            w.clone()
        };

        spawn_ssdp_responder(primary_ip, DLNA_RX_HTTP_PORT, session_stop);
        self.emit(DlnaReceiverEvent::State { status: st.clone() });
        tracing::info!(
            "DLNA MediaRenderer started as '{}' at http://{}:{}/dlna-rx/device.xml",
            name,
            primary_ip,
            DLNA_RX_HTTP_PORT
        );
        Ok(st)
    }

    pub fn stop(&self) -> DlnaReceiverStatus {
        if let Ok(guard) = self.stop_flag.lock() {
            guard.store(true, Ordering::SeqCst);
        }
        self.running.store(false, Ordering::SeqCst);
        if let Ok(mut m) = self.media.write() {
            *m = DlnaRxInternalMedia::default();
        }
        let st = {
            let mut w = self.status.write().unwrap();
            w.enabled = false;
            w.running = false;
            w.streaming = false;
            w.transport_state = "STOPPED".to_string();
            w.title.clear();
            w.artist.clear();
            w.album.clear();
            w.session_id = 0;
            w.clone()
        };
        self.emit(DlnaReceiverEvent::State { status: st.clone() });
        st
    }

    /// Stop only the current streaming session while keeping the DLNA MediaRenderer discoverable.
    pub fn disconnect_client(&self) -> DlnaReceiverStatus {
        if let Ok(mut m) = self.media.write() {
            m.position_sec = 0.0;
            m.current_uri.clear();
            m.current_metadata.clear();
            m.next_uri.clear();
        }
        let st = {
            let mut w = self.status.write().unwrap();
            w.streaming = false;
            w.transport_state = "STOPPED".to_string();
            w.title.clear();
            w.artist.clear();
            w.album.clear();
            w.session_id = 0;
            w.clone()
        };
        self.emit(DlnaReceiverEvent::State { status: st.clone() });
        st
    }

    pub fn update_playback_state(
        &self,
        position_sec: f64,
        duration_sec: f64,
        transport_state: Option<String>,
        volume: Option<u32>,
    ) {
        if let Ok(mut m) = self.media.write() {
            if position_sec.is_finite() && position_sec >= 0.0 {
                m.position_sec = position_sec;
            }
            if duration_sec.is_finite() && duration_sec > 0.0 {
                m.duration_sec = duration_sec;
            }
        }
        if let Ok(mut w) = self.status.write() {
            if let Some(ts) = transport_state {
                w.streaming = ts == "PLAYING" || ts == "TRANSITIONING" || ts == "PAUSED_PLAYBACK";
                w.transport_state = ts;
            }
            if let Some(v) = volume {
                w.volume = v.min(100);
            }
        }
    }

    /// Handle HTTP GET/POST for `/dlna-rx/*` served via `roo-streamer`.
    pub fn handle_http(
        &self,
        path: &str,
        soap_action: Option<&str>,
        body: &str,
    ) -> (u16, &'static str, String) {
        if !self.running.load(Ordering::Relaxed) {
            return (
                503,
                "text/plain; charset=utf-8",
                "DLNA receiver disabled".to_string(),
            );
        }

        match path {
            "/dlna-rx/device.xml" => {
                let name = self
                    .status
                    .read()
                    .map(|s| s.friendly_name.clone())
                    .unwrap_or_else(|_| "rooPlayer".to_string());
                (200, "text/xml; charset=utf-8", build_device_xml(&name))
            }
            "/dlna-rx/scpd/AVTransport.xml" => {
                (200, "text/xml; charset=utf-8", SCPD_AV_TRANSPORT.to_string())
            }
            "/dlna-rx/scpd/RenderingControl.xml" => (
                200,
                "text/xml; charset=utf-8",
                SCPD_RENDERING_CONTROL.to_string(),
            ),
            "/dlna-rx/scpd/ConnectionManager.xml" => (
                200,
                "text/xml; charset=utf-8",
                SCPD_CONNECTION_MANAGER.to_string(),
            ),
            "/dlna-rx/control/avtransport" => self.handle_av_transport_soap(soap_action, body),
            "/dlna-rx/control/rendering" => self.handle_rendering_soap(soap_action, body),
            "/dlna-rx/control/connection" => self.handle_connection_soap(soap_action, body),
            _ => (404, "text/plain; charset=utf-8", "Not Found".to_string()),
        }
    }

    fn handle_av_transport_soap(
        &self,
        soap_action: Option<&str>,
        body: &str,
    ) -> (u16, &'static str, String) {
        let action = extract_soap_action(soap_action, body);
        match action.as_str() {
            "SetAVTransportURI" => {
                let raw_uri = extract_xml_tag_text(body, "CurrentURI").unwrap_or_default();
                let uri = xml_unescape(raw_uri.trim());
                let raw_meta = extract_xml_tag_text(body, "CurrentURIMetaData").unwrap_or_default();
                let meta_xml = xml_unescape(&raw_meta);
                let didl = parse_didl_metadata(&meta_xml);
                let sid = self.session_seq.fetch_add(1, Ordering::SeqCst) + 1;

                {
                    let mut m = self.media.write().unwrap();
                    m.current_uri = uri.clone();
                    m.current_metadata = meta_xml;
                    m.next_uri.clear();
                    m.title = didl.title.clone();
                    m.artist = didl.artist.clone();
                    m.album = didl.album.clone();
                    m.cover_url = didl.cover_url.clone();
                    m.position_sec = 0.0;
                    m.duration_sec = didl.duration_sec;
                }
                let st = {
                    let mut w = self.status.write().unwrap();
                    w.session_id = sid;
                    w.title = if didl.title.is_empty() {
                        "DLNA Stream".to_string()
                    } else {
                        didl.title.clone()
                    };
                    w.artist = didl.artist.clone();
                    w.album = didl.album.clone();
                    w.transport_state = "TRANSITIONING".to_string();
                    w.streaming = true;
                    w.clone()
                };
                self.emit(DlnaReceiverEvent::State { status: st });
                if !uri.is_empty() {
                    self.emit(DlnaReceiverEvent::LoadTrack {
                        session_id: sid,
                        uri,
                        title: if didl.title.is_empty() {
                            "DLNA Stream".to_string()
                        } else {
                            didl.title
                        },
                        artist: didl.artist,
                        album: didl.album,
                        cover_url: didl.cover_url,
                        duration_sec: didl.duration_sec,
                    });
                }
                soap_ok(
                    "SetAVTransportURI",
                    "urn:schemas-upnp-org:service:AVTransport:1",
                    "",
                )
            }
            "SetNextAVTransportURI" => {
                let raw_uri = extract_xml_tag_text(body, "NextURI").unwrap_or_default();
                let uri = xml_unescape(raw_uri.trim());
                let raw_meta = extract_xml_tag_text(body, "NextURIMetaData").unwrap_or_default();
                let meta_xml = xml_unescape(&raw_meta);
                let didl = parse_didl_metadata(&meta_xml);
                if let Ok(mut m) = self.media.write() {
                    m.next_uri = uri.clone();
                }
                if !uri.is_empty() {
                    self.emit(DlnaReceiverEvent::QueueNext {
                        uri,
                        title: didl.title,
                        artist: didl.artist,
                        album: didl.album,
                        cover_url: didl.cover_url,
                    });
                }
                soap_ok(
                    "SetNextAVTransportURI",
                    "urn:schemas-upnp-org:service:AVTransport:1",
                    "",
                )
            }
            "Play" => {
                let st = {
                    let mut w = self.status.write().unwrap();
                    if w.session_id == 0 {
                        w.session_id = self.session_seq.fetch_add(1, Ordering::SeqCst) + 1;
                    }
                    w.streaming = true;
                    w.transport_state = "PLAYING".to_string();
                    w.clone()
                };
                let sid = st.session_id;
                self.emit(DlnaReceiverEvent::State { status: st });
                self.emit(DlnaReceiverEvent::Play { session_id: sid });
                soap_ok("Play", "urn:schemas-upnp-org:service:AVTransport:1", "")
            }
            "Pause" => {
                let st = {
                    let mut w = self.status.write().unwrap();
                    w.transport_state = "PAUSED_PLAYBACK".to_string();
                    w.clone()
                };
                self.emit(DlnaReceiverEvent::State { status: st });
                self.emit(DlnaReceiverEvent::Pause);
                soap_ok("Pause", "urn:schemas-upnp-org:service:AVTransport:1", "")
            }
            "Stop" => {
                let st = self.disconnect_client();
                let _ = st;
                self.emit(DlnaReceiverEvent::Stop);
                soap_ok("Stop", "urn:schemas-upnp-org:service:AVTransport:1", "")
            }
            "Seek" => {
                let target = extract_xml_tag_text(body, "Target").unwrap_or_default();
                let secs = parse_hhmmss_seconds(&target);
                if let Ok(mut m) = self.media.write() {
                    m.position_sec = secs;
                }
                self.emit(DlnaReceiverEvent::Seek { seconds: secs });
                soap_ok("Seek", "urn:schemas-upnp-org:service:AVTransport:1", "")
            }
            "GetTransportInfo" => {
                let state = self
                    .status
                    .read()
                    .map(|s| s.transport_state.clone())
                    .unwrap_or_else(|_| "STOPPED".to_string());
                let inner = format!(
                    "<CurrentTransportState>{}</CurrentTransportState>\
                     <CurrentTransportStatus>OK</CurrentTransportStatus>\
                     <CurrentSpeed>1</CurrentSpeed>",
                    xml_escape(&state)
                );
                soap_ok(
                    "GetTransportInfo",
                    "urn:schemas-upnp-org:service:AVTransport:1",
                    &inner,
                )
            }
            "GetPositionInfo" => {
                let m = self.media.read().unwrap().clone();
                let dur = format_hhmmss(m.duration_sec);
                let rel = format_hhmmss(m.position_sec);
                let track = if m.current_uri.is_empty() { 0 } else { 1 };
                let inner = format!(
                    "<Track>{}</Track>\
                     <TrackDuration>{}</TrackDuration>\
                     <TrackMetaData>{}</TrackMetaData>\
                     <TrackURI>{}</TrackURI>\
                     <RelTime>{}</RelTime>\
                     <AbsTime>{}</AbsTime>\
                     <RelCount>2147483647</RelCount>\
                     <AbsCount>2147483647</AbsCount>",
                    track,
                    dur,
                    xml_escape(&m.current_metadata),
                    xml_escape(&m.current_uri),
                    rel,
                    rel
                );
                soap_ok(
                    "GetPositionInfo",
                    "urn:schemas-upnp-org:service:AVTransport:1",
                    &inner,
                )
            }
            "GetMediaInfo" => {
                let m = self.media.read().unwrap().clone();
                let dur = format_hhmmss(m.duration_sec);
                let nr = if m.current_uri.is_empty() { 0 } else { 1 };
                let inner = format!(
                    "<NrTracks>{}</NrTracks>\
                     <MediaDuration>{}</MediaDuration>\
                     <CurrentURI>{}</CurrentURI>\
                     <CurrentURIMetaData>{}</CurrentURIMetaData>\
                     <NextURI>{}</NextURI>\
                     <NextURIMetaData></NextURIMetaData>\
                     <PlayMedium>NETWORK</PlayMedium>\
                     <RecordMedium>NOT_IMPLEMENTED</RecordMedium>\
                     <WriteStatus>NOT_IMPLEMENTED</WriteStatus>",
                    nr,
                    dur,
                    xml_escape(&m.current_uri),
                    xml_escape(&m.current_metadata),
                    xml_escape(&m.next_uri)
                );
                soap_ok(
                    "GetMediaInfo",
                    "urn:schemas-upnp-org:service:AVTransport:1",
                    &inner,
                )
            }
            "GetDeviceCapabilities" => soap_ok(
                "GetDeviceCapabilities",
                "urn:schemas-upnp-org:service:AVTransport:1",
                "<PlayMedia>NETWORK</PlayMedia><RecMedia>NOT_IMPLEMENTED</RecMedia><RecQualityModes>NOT_IMPLEMENTED</RecQualityModes>",
            ),
            "GetTransportSettings" => soap_ok(
                "GetTransportSettings",
                "urn:schemas-upnp-org:service:AVTransport:1",
                "<PlayMode>NORMAL</PlayMode><RecQualityMode>NOT_IMPLEMENTED</RecQualityMode>",
            ),
            _ => soap_ok(
                &action,
                "urn:schemas-upnp-org:service:AVTransport:1",
                "",
            ),
        }
    }

    fn handle_rendering_soap(
        &self,
        soap_action: Option<&str>,
        body: &str,
    ) -> (u16, &'static str, String) {
        let action = extract_soap_action(soap_action, body);
        match action.as_str() {
            "GetVolume" => {
                let vol = self.status.read().map(|s| s.volume).unwrap_or(100);
                soap_ok(
                    "GetVolume",
                    "urn:schemas-upnp-org:service:RenderingControl:1",
                    &format!("<CurrentVolume>{}</CurrentVolume>", vol),
                )
            }
            "SetVolume" => {
                let raw = extract_xml_tag_text(body, "DesiredVolume").unwrap_or_default();
                let vol = raw.trim().parse::<u32>().unwrap_or(100).min(100);
                let st = {
                    let mut w = self.status.write().unwrap();
                    w.volume = vol;
                    w.clone()
                };
                self.emit(DlnaReceiverEvent::State { status: st });
                self.emit(DlnaReceiverEvent::Volume { volume: vol });
                soap_ok(
                    "SetVolume",
                    "urn:schemas-upnp-org:service:RenderingControl:1",
                    "",
                )
            }
            "GetMute" => {
                let muted = self.media.read().map(|m| m.muted).unwrap_or(false);
                soap_ok(
                    "GetMute",
                    "urn:schemas-upnp-org:service:RenderingControl:1",
                    &format!("<CurrentMute>{}</CurrentMute>", if muted { 1 } else { 0 }),
                )
            }
            "SetMute" => {
                let raw = extract_xml_tag_text(body, "DesiredMute").unwrap_or_default();
                let muted = matches!(raw.trim().to_ascii_lowercase().as_str(), "1" | "true");
                if let Ok(mut m) = self.media.write() {
                    m.muted = muted;
                }
                self.emit(DlnaReceiverEvent::Mute { muted });
                soap_ok(
                    "SetMute",
                    "urn:schemas-upnp-org:service:RenderingControl:1",
                    "",
                )
            }
            _ => soap_ok(
                &action,
                "urn:schemas-upnp-org:service:RenderingControl:1",
                "",
            ),
        }
    }

    fn handle_connection_soap(
        &self,
        soap_action: Option<&str>,
        body: &str,
    ) -> (u16, &'static str, String) {
        let action = extract_soap_action(soap_action, body);
        match action.as_str() {
            "GetProtocolInfo" => {
                let sink = "http-get:*:audio/flac:*,http-get:*:audio/wav:*,http-get:*:audio/x-wav:*,http-get:*:audio/L16:*,http-get:*:audio/x-dsf:*,http-get:*:audio/dsd:*,http-get:*:audio/mp4:*,http-get:*:audio/aac:*,http-get:*:audio/mpeg:*,http-get:*:audio/aiff:*,http-get:*:audio/ogg:*,http-get:*:*:*";
                soap_ok(
                    "GetProtocolInfo",
                    "urn:schemas-upnp-org:service:ConnectionManager:1",
                    &format!("<Source></Source><Sink>{}</Sink>", xml_escape(sink)),
                )
            }
            "GetCurrentConnectionIDs" => soap_ok(
                "GetCurrentConnectionIDs",
                "urn:schemas-upnp-org:service:ConnectionManager:1",
                "<ConnectionIDs>0</ConnectionIDs>",
            ),
            "GetCurrentConnectionInfo" => soap_ok(
                "GetCurrentConnectionInfo",
                "urn:schemas-upnp-org:service:ConnectionManager:1",
                "<RcsID>0</RcsID><AVTransportID>0</AVTransportID><ProtocolInfo></ProtocolInfo><PeerConnectionManager></PeerConnectionManager><PeerConnectionID>-1</PeerConnectionID><Direction>Input</Direction><Status>OK</Status>",
            ),
            _ => soap_ok(
                &action,
                "urn:schemas-upnp-org:service:ConnectionManager:1",
                "",
            ),
        }
    }
}

fn soap_ok(action: &str, service_urn: &str, inner_xml: &str) -> (u16, &'static str, String) {
    let xml = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
         <s:Body><u:{act}Response xmlns:u=\"{urn}\">{body}</u:{act}Response></s:Body></s:Envelope>",
        act = action,
        urn = service_urn,
        body = inner_xml
    );
    (200, "text/xml; charset=utf-8", xml)
}

fn extract_soap_action(soap_action: Option<&str>, body: &str) -> String {
    if let Some(hdr) = soap_action {
        if let Some((_, act)) = hdr.split_once('#') {
            return act.trim().trim_matches('"').to_string();
        }
    }
    // Fallback: inspect <u:ActionName ...> inside SOAP Body
    if let Some(pos) = body.find("<u:") {
        let rest = &body[pos + 3..];
        let end = rest
            .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
            .unwrap_or(rest.len());
        return rest[..end].to_string();
    }
    String::new()
}

fn detect_primary_ipv4() -> Ipv4Addr {
    for probe in ["192.168.1.1:80", "10.0.0.1:80", "8.8.8.8:80"] {
        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            if sock.connect(probe).is_ok() {
                if let Ok(SocketAddr::V4(addr)) = sock.local_addr() {
                    let ip = *addr.ip();
                    if !ip.is_loopback() && !ip.is_unspecified() {
                        return ip;
                    }
                }
            }
        }
    }
    Ipv4Addr::LOCALHOST
}

fn ssdp_service_targets() -> [(&'static str, String); 5] {
    [
        ("upnp:rootdevice", format!("{}::upnp:rootdevice", DLNA_RX_UDN)),
        (DLNA_RX_UDN, DLNA_RX_UDN.to_string()),
        (
            "urn:schemas-upnp-org:device:MediaRenderer:1",
            format!("{}::urn:schemas-upnp-org:device:MediaRenderer:1", DLNA_RX_UDN),
        ),
        (
            "urn:schemas-upnp-org:service:AVTransport:1",
            format!("{}::urn:schemas-upnp-org:service:AVTransport:1", DLNA_RX_UDN),
        ),
        (
            "urn:schemas-upnp-org:service:RenderingControl:1",
            format!("{}::urn:schemas-upnp-org:service:RenderingControl:1", DLNA_RX_UDN),
        ),
    ]
}

fn build_ssdp_notify(location: &str, nt: &str, usn: &str, nts: &str) -> String {
    format!(
        "NOTIFY * HTTP/1.1\r\n\
         HOST: 239.255.255.250:1900\r\n\
         CACHE-CONTROL: max-age=1800\r\n\
         LOCATION: {}\r\n\
         NT: {}\r\n\
         NTS: {}\r\n\
         SERVER: rooPlayer/1.0 UPnP/1.0 DLNA/1.5\r\n\
         USN: {}\r\n\r\n",
        location, nt, nts, usn
    )
}

fn build_ssdp_msearch_response(location: &str, st: &str, usn: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\n\
         CACHE-CONTROL: max-age=1800\r\n\
         EXT:\r\n\
         LOCATION: {}\r\n\
         SERVER: rooPlayer/1.0 UPnP/1.0 DLNA/1.5\r\n\
         ST: {}\r\n\
         USN: {}\r\n\r\n",
        location, st, usn
    )
}

fn spawn_ssdp_responder(local_ip: Ipv4Addr, port: u16, stop_flag: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let Ok(sock2) = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)) else {
            return;
        };
        let _ = sock2.set_reuse_address(true);
        #[cfg(not(target_os = "windows"))]
        let _ = sock2.set_reuse_port(true);

        let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, SSDP_PORT);
        if sock2.bind(&bind_addr.into()).is_err() {
            tracing::warn!("DLNA SSDP responder could not bind port 1900; falling back to outbound announce only");
            let fallback = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0);
            if sock2.bind(&fallback.into()).is_err() {
                return;
            }
        }
        if !local_ip.is_loopback() {
            let _ = sock2.set_multicast_if_v4(&local_ip);
            let _ = sock2.set_multicast_ttl_v4(4);
        }
        let sock: UdpSocket = sock2.into();
        let _ = sock.join_multicast_v4(&SSDP_ADDR, &Ipv4Addr::UNSPECIFIED);
        for ip in list_local_ipv4_interfaces() {
            let _ = sock.join_multicast_v4(&SSDP_ADDR, &ip);
        }
        let _ = sock.set_read_timeout(Some(Duration::from_millis(400)));

        let location = format!("http://{}:{}/dlna-rx/device.xml", local_ip, port);
        let ssdp_dest = SocketAddr::V4(SocketAddrV4::new(SSDP_ADDR, SSDP_PORT));
        let targets = ssdp_service_targets();

        let send_alive = |s: &UdpSocket| {
            for (nt, usn) in &targets {
                let pkt = build_ssdp_notify(&location, nt, usn, "ssdp:alive");
                let _ = s.send_to(pkt.as_bytes(), ssdp_dest);
            }
        };

        send_alive(&sock);
        let mut last_alive = Instant::now();
        let mut buf = [0u8; 2048];

        while !stop_flag.load(Ordering::Relaxed) {
            if last_alive.elapsed() >= Duration::from_secs(45) {
                send_alive(&sock);
                last_alive = Instant::now();
            }
            if let Ok((len, src)) = sock.recv_from(&mut buf) {
                let text = String::from_utf8_lossy(&buf[..len]);
                let first_line = text.lines().next().unwrap_or("");
                if !first_line.to_ascii_uppercase().starts_with("M-SEARCH") {
                    continue;
                }
                // Avoid responding to loopback M-SEARCH when possible if matched, though self-exclusion handles it cleanly too
                if let IpAddr::V4(v4) = src.ip() {
                    if v4.is_loopback() {
                        continue;
                    }
                }
                let st_req = text
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        if k.trim().eq_ignore_ascii_case("ST") {
                            Some(v.trim().to_string())
                        } else {
                            None
                        }
                    })
                    .unwrap_or_default();
                let st_lower = st_req.to_ascii_lowercase();
                for (nt, usn) in &targets {
                    if st_lower == "ssdp:all" || nt.eq_ignore_ascii_case(&st_req) {
                        let resp = build_ssdp_msearch_response(&location, nt, usn);
                        let _ = sock.send_to(resp.as_bytes(), src);
                    }
                }
            }
        }

        // Send ssdp:byebye on stop so control points immediately remove rooPlayer
        for (nt, usn) in &targets {
            let pkt = build_ssdp_notify(&location, nt, usn, "ssdp:byebye");
            let _ = sock.send_to(pkt.as_bytes(), ssdp_dest);
        }
        tracing::info!("DLNA SSDP responder stopped");
    });
}

#[derive(Debug, Clone, Default)]
pub struct ParsedDidlMetadata {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub cover_url: String,
    pub duration_sec: f64,
}

pub fn parse_didl_metadata(didl_xml: &str) -> ParsedDidlMetadata {
    let mut out = ParsedDidlMetadata::default();
    if didl_xml.trim().is_empty() {
        return out;
    }
    if let Some(t) = extract_xml_tag_text(didl_xml, "dc:title") {
        out.title = xml_unescape(t.trim());
    }
    if let Some(a) = extract_xml_tag_text(didl_xml, "upnp:artist")
        .or_else(|| extract_xml_tag_text(didl_xml, "dc:creator"))
    {
        out.artist = xml_unescape(a.trim());
    }
    if let Some(al) = extract_xml_tag_text(didl_xml, "upnp:album") {
        out.album = xml_unescape(al.trim());
    }
    if let Some(art) = extract_xml_tag_text(didl_xml, "upnp:albumArtURI") {
        out.cover_url = xml_unescape(art.trim());
    }
    // Extract duration="..." attribute from <res ... duration="0:04:12" ...>
    if let Some(res_pos) = didl_xml.find("<res") {
        if let Some(gt) = didl_xml[res_pos..].find('>') {
            let res_open = &didl_xml[res_pos..res_pos + gt];
            if let Some(dur_attr) = extract_attr(res_open, "duration") {
                out.duration_sec = parse_hhmmss_seconds(&dur_attr);
            }
        }
    }
    out
}

fn extract_attr(tag_open: &str, attr_name: &str) -> Option<String> {
    let needle = format!("{}=", attr_name);
    let pos = tag_open.find(&needle)?;
    let after = tag_open[pos + needle.len()..].trim_start();
    let quote = after.chars().next()?;
    if quote != '"' && quote != '\'' {
        return None;
    }
    let rest = &after[1..];
    let end = rest.find(quote)?;
    Some(rest[..end].to_string())
}

fn extract_xml_tag_text(xml: &str, tag: &str) -> Option<String> {
    let open_prefix = format!("<{}", tag);
    let start_idx = xml.find(&open_prefix)?;
    let after_open = &xml[start_idx + open_prefix.len()..];
    let next_ch = after_open.chars().next()?;
    if next_ch != '>' && !next_ch.is_whitespace() && next_ch != '/' {
        return None;
    }
    let open_end = after_open.find('>')?;
    let content_start = start_idx + open_prefix.len() + open_end + 1;
    let close_tag = format!("</{}>", tag);
    let content_rel_end = xml[content_start..].find(&close_tag)?;
    Some(xml[content_start..content_start + content_rel_end].to_string())
}

pub fn parse_hhmmss_seconds(s: &str) -> f64 {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    match parts.len() {
        3 => {
            let h = parts[0].parse::<f64>().unwrap_or(0.0);
            let m = parts[1].parse::<f64>().unwrap_or(0.0);
            let sec = parts[2].parse::<f64>().unwrap_or(0.0);
            (h * 3600.0 + m * 60.0 + sec).max(0.0)
        }
        2 => {
            let m = parts[0].parse::<f64>().unwrap_or(0.0);
            let sec = parts[1].parse::<f64>().unwrap_or(0.0);
            (m * 60.0 + sec).max(0.0)
        }
        1 => trimmed.parse::<f64>().unwrap_or(0.0).max(0.0),
        _ => 0.0,
    }
}

fn format_hhmmss(sec: f64) -> String {
    let total = if sec.is_finite() && sec > 0.0 {
        sec.round() as u64
    } else {
        0
    };
    let h = total / 3600;
    let m = (total % 3600) / 60;
    let s = total % 60;
    format!("{:02}:{:02}:{:02}", h, m, s)
}

pub fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

pub fn build_device_xml(friendly_name: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
<root xmlns=\"urn:schemas-upnp-org:device-1-0\">\
  <specVersion><major>1</major><minor>0</minor></specVersion>\
  <device>\
    <deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>\
    <friendlyName>{name}</friendlyName>\
    <manufacturer>rooPlayer</manufacturer>\
    <modelName>rooPlayer DLNA Receiver</modelName>\
    <modelNumber>1.0</modelNumber>\
    <UDN>{udn}</UDN>\
    <serviceList>\
      <service>\
        <serviceType>urn:schemas-upnp-org:service:AVTransport:1</serviceType>\
        <serviceId>urn:upnp-org:serviceId:AVTransport</serviceId>\
        <SCPDURL>/dlna-rx/scpd/AVTransport.xml</SCPDURL>\
        <controlURL>/dlna-rx/control/avtransport</controlURL>\
        <eventSubURL>/dlna-rx/event/avtransport</eventSubURL>\
      </service>\
      <service>\
        <serviceType>urn:schemas-upnp-org:service:RenderingControl:1</serviceType>\
        <serviceId>urn:upnp-org:serviceId:RenderingControl</serviceId>\
        <SCPDURL>/dlna-rx/scpd/RenderingControl.xml</SCPDURL>\
        <controlURL>/dlna-rx/control/rendering</controlURL>\
        <eventSubURL>/dlna-rx/event/rendering</eventSubURL>\
      </service>\
      <service>\
        <serviceType>urn:schemas-upnp-org:service:ConnectionManager:1</serviceType>\
        <serviceId>urn:upnp-org:serviceId:ConnectionManager</serviceId>\
        <SCPDURL>/dlna-rx/scpd/ConnectionManager.xml</SCPDURL>\
        <controlURL>/dlna-rx/control/connection</controlURL>\
        <eventSubURL>/dlna-rx/event/connection</eventSubURL>\
      </service>\
    </serviceList>\
  </device>\
</root>",
        name = xml_escape(friendly_name),
        udn = DLNA_RX_UDN
    )
}

const SCPD_AV_TRANSPORT: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<scpd xmlns="urn:schemas-upnp-org:service-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <actionList>
    <action><name>SetAVTransportURI</name></action>
    <action><name>SetNextAVTransportURI</name></action>
    <action><name>Play</name></action>
    <action><name>Pause</name></action>
    <action><name>Stop</name></action>
    <action><name>Seek</name></action>
    <action><name>GetTransportInfo</name></action>
    <action><name>GetPositionInfo</name></action>
    <action><name>GetMediaInfo</name></action>
    <action><name>GetDeviceCapabilities</name></action>
    <action><name>GetTransportSettings</name></action>
  </actionList>
  <serviceStateTable>
    <stateVariable sendEvents="no"><name>TransportState</name><dataType>string</dataType></stateVariable>
  </serviceStateTable>
</scpd>"#;

const SCPD_RENDERING_CONTROL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<scpd xmlns="urn:schemas-upnp-org:service-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <actionList>
    <action><name>GetVolume</name></action>
    <action><name>SetVolume</name></action>
    <action><name>GetMute</name></action>
    <action><name>SetMute</name></action>
  </actionList>
  <serviceStateTable>
    <stateVariable sendEvents="no"><name>Volume</name><dataType>ui2</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>Mute</name><dataType>boolean</dataType></stateVariable>
  </serviceStateTable>
</scpd>"#;

const SCPD_CONNECTION_MANAGER: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<scpd xmlns="urn:schemas-upnp-org:service-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <actionList>
    <action><name>GetProtocolInfo</name></action>
    <action><name>GetCurrentConnectionIDs</name></action>
    <action><name>GetCurrentConnectionInfo</name></action>
  </actionList>
  <serviceStateTable>
    <stateVariable sendEvents="no"><name>SinkProtocolInfo</name><dataType>string</dataType></stateVariable>
  </serviceStateTable>
</scpd>"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_device_xml_and_hhmmss_parse() {
        let xml = build_device_xml("rooPlayer Living");
        assert!(xml.contains("MediaRenderer:1"));
        assert!(xml.contains("<friendlyName>rooPlayer Living</friendlyName>"));
        assert!(xml.contains(DLNA_RX_UDN));
        assert!((parse_hhmmss_seconds("0:04:12") - 252.0).abs() < 1e-6);
        assert!((parse_hhmmss_seconds("01:02:03.5") - 3723.5).abs() < 1e-6);
    }

    #[test]
    fn test_parse_didl_and_soap_roundtrip() {
        let didl = r#"<DIDL-Lite xmlns:dc="http://purl.org/dc/elements/1.1/" xmlns:upnp="urn:schemas-upnp-org:metadata-1-0/upnp/"><item><dc:title>Blue &amp; Green</dc:title><upnp:artist>Miles Davis</upnp:artist><upnp:album>Kind of Blue</upnp:album><upnp:albumArtURI>http://192.168.1.2/art.jpg</upnp:albumArtURI><res duration="0:05:27">http://192.168.1.2/track.flac</res></item></DIDL-Lite>"#;
        let parsed = parse_didl_metadata(didl);
        assert_eq!(parsed.title, "Blue & Green");
        assert_eq!(parsed.artist, "Miles Davis");
        assert_eq!(parsed.album, "Kind of Blue");
        assert_eq!(parsed.cover_url, "http://192.168.1.2/art.jpg");
        assert!((parsed.duration_sec - 327.0).abs() < 1e-6);

        let ctrl = DlnaReceiverController::new();
        ctrl.running.store(true, Ordering::SeqCst);
        let set_body = format!(
            "<s:Body><u:SetAVTransportURI><InstanceID>0</InstanceID><CurrentURI>http://192.168.1.2/track.flac</CurrentURI><CurrentURIMetaData>{}</CurrentURIMetaData></u:SetAVTransportURI></s:Body>",
            xml_escape(didl)
        );
        let (st, _, _) = ctrl.handle_http(
            "/dlna-rx/control/avtransport",
            Some("\"urn:schemas-upnp-org:service:AVTransport:1#SetAVTransportURI\""),
            &set_body,
        );
        assert_eq!(st, 200);
        assert_eq!(ctrl.status().title, "Blue & Green");

        let (st2, _, _) = ctrl.handle_http(
            "/dlna-rx/control/avtransport",
            Some("\"urn:schemas-upnp-org:service:AVTransport:1#Play\""),
            "<s:Body><u:Play><InstanceID>0</InstanceID><Speed>1</Speed></u:Play></s:Body>",
        );
        assert_eq!(st2, 200);
        assert_eq!(ctrl.status().transport_state, "PLAYING");

        let (st3, _, vol_xml) = ctrl.handle_http(
            "/dlna-rx/control/rendering",
            Some("\"urn:schemas-upnp-org:service:RenderingControl:1#SetVolume\""),
            "<s:Body><u:SetVolume><DesiredVolume>73</DesiredVolume></u:SetVolume></s:Body>",
        );
        assert_eq!(st3, 200);
        let _ = vol_xml;
        assert_eq!(ctrl.status().volume, 73);
    }
}

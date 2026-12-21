//! Pure-Rust UPnP / DLNA MediaRenderer (`MediaRenderer:1`) receiver.
//!
//! Advertises rooPlayer on LAN via SSDP (`239.255.255.250:1900`), serves UPnP XML
//! descriptions and SOAP control actions (`/dlna-rx/*` hosted by `roo-streamer`),
//! and forwards incoming tracks/control commands to rooPlayer's active audio zone
//! with full `roo-dsp` upsampling / DSD modulation.

use crate::controller::{parse_duration_hhmmss, xml_escape};
use crate::ssdp::{
    detect_primary_lan_ipv4, is_cgnat_ipv4, list_local_ipv4_interfaces, push_dlna_diag,
};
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
const SINK_PROTOCOL_INFO: &str = "http-get:*:audio/flac:*,http-get:*:audio/x-flac:*,http-get:*:audio/wav:*,http-get:*:audio/x-wav:*,http-get:*:audio/L24:*,http-get:*:audio/L16:*,http-get:*:audio/dsf:*,http-get:*:audio/x-dsf:*,http-get:*:audio/dff:*,http-get:*:audio/x-dff:*,http-get:*:audio/dsd:*,http-get:*:audio/alac:*,http-get:*:audio/mp4:*,http-get:*:audio/aac:*,http-get:*:audio/mpeg:*,http-get:*:audio/aiff:*,http-get:*:audio/x-aiff:*,http-get:*:audio/ogg:*,http-get:*:*:*";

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

#[derive(Debug, Clone)]
struct OpenHomeTrack {
    id: u32,
    uri: String,
    metadata: String,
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
    // OpenHome Playlist state
    oh_playlist: Vec<OpenHomeTrack>,
    oh_next_id: u32,
    oh_current_id: u32,
    oh_token: u32,
    oh_standby: bool,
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

        let advertise_ips = select_advertise_ipv4_interfaces();
        let primary_ip = advertise_ips[0];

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

        spawn_ssdp_responder(advertise_ips.clone(), DLNA_RX_HTTP_PORT, session_stop);
        self.emit(DlnaReceiverEvent::State { status: st.clone() });
        let iface_list = advertise_ips
            .iter()
            .map(|ip| ip.to_string())
            .collect::<Vec<_>>()
            .join(", ");
        push_dlna_diag(
            "INFO",
            format!(
                "DLNA MediaRenderer started as '{}' at http://{}:{}/dlna-rx/device.xml (advertise_ifaces=[{}])",
                name, primary_ip, DLNA_RX_HTTP_PORT, iface_list
            ),
        );
        tracing::info!(
            "DLNA MediaRenderer started as '{}' at http://{}:{}/dlna-rx/device.xml (advertise_ifaces=[{}])",
            name,
            primary_ip,
            DLNA_RX_HTTP_PORT,
            iface_list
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
            "/dlna-rx/scpd/OhProduct.xml" => {
                (200, "text/xml; charset=utf-8", SCPD_OH_PRODUCT.to_string())
            }
            "/dlna-rx/scpd/OhPlaylist.xml" => {
                (200, "text/xml; charset=utf-8", SCPD_OH_PLAYLIST.to_string())
            }
            "/dlna-rx/scpd/OhTime.xml" => {
                (200, "text/xml; charset=utf-8", SCPD_OH_TIME.to_string())
            }
            "/dlna-rx/scpd/OhInfo.xml" => {
                (200, "text/xml; charset=utf-8", SCPD_OH_INFO.to_string())
            }
            "/dlna-rx/scpd/OhVolume.xml" => {
                (200, "text/xml; charset=utf-8", SCPD_OH_VOLUME.to_string())
            }
            "/dlna-rx/control/avtransport" => self.handle_av_transport_soap(soap_action, body),
            "/dlna-rx/control/rendering" => self.handle_rendering_soap(soap_action, body),
            "/dlna-rx/control/connection" => self.handle_connection_soap(soap_action, body),
            "/dlna-rx/control/oh-product" => self.handle_oh_product_soap(soap_action, body),
            "/dlna-rx/control/oh-playlist" => self.handle_oh_playlist_soap(soap_action, body),
            "/dlna-rx/control/oh-time" => self.handle_oh_time_soap(soap_action, body),
            "/dlna-rx/control/oh-info" => self.handle_oh_info_soap(soap_action, body),
            "/dlna-rx/control/oh-volume" => self.handle_oh_volume_soap(soap_action, body),
            "/dlna-rx/event/avtransport"
            | "/dlna-rx/event/rendering"
            | "/dlna-rx/event/connection"
            | "/dlna-rx/event/oh-product"
            | "/dlna-rx/event/oh-playlist"
            | "/dlna-rx/event/oh-time"
            | "/dlna-rx/event/oh-info"
            | "/dlna-rx/event/oh-volume" => {
                if soap_action
                    .map(|m| m.eq_ignore_ascii_case("UNSUBSCRIBE"))
                    .unwrap_or(false)
                {
                    (200, "text/plain; charset=utf-8", String::new())
                } else {
                    (
                        200,
                        "text/xml; charset=utf-8",
                        self.build_gena_initial_notify_xml(path),
                    )
                }
            }
            _ => (404, "text/plain; charset=utf-8", "Not Found".to_string()),
        }
    }

    fn build_gena_initial_notify_xml(&self, path: &str) -> String {
        match path {
            "/dlna-rx/event/avtransport" => {
                let state = self
                    .status
                    .read()
                    .map(|s| s.transport_state.clone())
                    .unwrap_or_else(|_| "STOPPED".to_string());
                let event = format!(
                    "<Event xmlns=\"urn:schemas-upnp-org:metadata-1-0/AVT/\">\
                     <InstanceID val=\"0\">\
                     <TransportState val=\"{}\"/>\
                     <TransportStatus val=\"OK\"/>\
                     <CurrentPlayMode val=\"NORMAL\"/>\
                     <CurrentTransportActions val=\"Play,Pause,Stop,Seek\"/>\
                     </InstanceID></Event>",
                    xml_escape(&state)
                );
                format!(
                    "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                     <e:propertyset xmlns:e=\"urn:schemas-upnp-org:event-1-0\">\
                     <e:property><LastChange>{}</LastChange></e:property>\
                     </e:propertyset>",
                    xml_escape(&event)
                )
            }
            "/dlna-rx/event/rendering" => {
                let vol = self.status.read().map(|s| s.volume).unwrap_or(100);
                let muted = self.media.read().map(|m| m.muted).unwrap_or(false);
                let event = format!(
                    "<Event xmlns=\"urn:schemas-upnp-org:metadata-1-0/RCS/\">\
                     <InstanceID val=\"0\">\
                     <Mute channel=\"Master\" val=\"{}\"/>\
                     <Volume channel=\"Master\" val=\"{}\"/>\
                     </InstanceID></Event>",
                    if muted { 1 } else { 0 },
                    vol
                );
                format!(
                    "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                     <e:propertyset xmlns:e=\"urn:schemas-upnp-org:event-1-0\">\
                     <e:property><LastChange>{}</LastChange></e:property>\
                     </e:propertyset>",
                    xml_escape(&event)
                )
            }
            _ => format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                 <e:propertyset xmlns:e=\"urn:schemas-upnp-org:event-1-0\">\
                 <e:property><SourceProtocolInfo></SourceProtocolInfo></e:property>\
                 <e:property><SinkProtocolInfo>{}</SinkProtocolInfo></e:property>\
                 <e:property><CurrentConnectionIDs>0</CurrentConnectionIDs></e:property>\
                 </e:propertyset>",
                xml_escape(SINK_PROTOCOL_INFO)
            ),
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
            "GetCurrentTransportActions" => soap_ok(
                "GetCurrentTransportActions",
                "urn:schemas-upnp-org:service:AVTransport:1",
                "<Actions>Play,Pause,Stop,Seek</Actions>",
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
            "GetProtocolInfo" => soap_ok(
                "GetProtocolInfo",
                "urn:schemas-upnp-org:service:ConnectionManager:1",
                &format!(
                    "<Source></Source><Sink>{}</Sink>",
                    xml_escape(SINK_PROTOCOL_INFO)
                ),
            ),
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

    fn load_oh_track(&self, track: &OpenHomeTrack, auto_play: bool) {
        let parsed = parse_didl_metadata(&track.metadata);
        let session_id = self.session_seq.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut m) = self.media.write() {
            m.oh_current_id = track.id;
            m.current_uri = track.uri.clone();
            m.current_metadata = track.metadata.clone();
            m.title = parsed.title.clone();
            m.artist = parsed.artist.clone();
            m.album = parsed.album.clone();
            m.cover_url = parsed.cover_url.clone();
            m.position_sec = 0.0;
            m.duration_sec = parsed.duration_sec;
        }
        let st_clone = if let Ok(mut st) = self.status.write() {
            st.session_id = session_id;
            st.transport_state = if auto_play {
                "PLAYING".to_string()
            } else {
                "STOPPED".to_string()
            };
            st.streaming = true;
            st.title = if parsed.title.is_empty() {
                "OpenHome Stream".to_string()
            } else {
                parsed.title.clone()
            };
            st.artist = parsed.artist.clone();
            st.album = parsed.album.clone();
            Some(st.clone())
        } else {
            None
        };
        if let Some(status) = st_clone {
            self.emit(DlnaReceiverEvent::State { status });
        }
        self.emit(DlnaReceiverEvent::LoadTrack {
            session_id,
            uri: track.uri.clone(),
            title: if parsed.title.is_empty() {
                "OpenHome Stream".to_string()
            } else {
                parsed.title
            },
            artist: parsed.artist,
            album: parsed.album,
            cover_url: parsed.cover_url,
            duration_sec: parsed.duration_sec,
        });
        if auto_play {
            self.emit(DlnaReceiverEvent::Play { session_id });
        }
    }

    fn handle_oh_product_soap(
        &self,
        soap_action: Option<&str>,
        body: &str,
    ) -> (u16, &'static str, String) {
        const URN: &str = "urn:av-openhome-org:service:Product:1";
        let action = extract_soap_action(soap_action, body);
        let name = self
            .status
            .read()
            .map(|s| s.friendly_name.clone())
            .unwrap_or_else(|_| "rooPlayer".to_string());
        let src_xml = "<SourceList><Source><Name>Playlist</Name><Type>Playlist</Type><Visible>true</Visible></Source></SourceList>";
        match action.as_str() {
            "Manufacturer" => soap_ok(
                "Manufacturer",
                URN,
                "<Name>rooPlayer</Name><Info>rooPlayer Audiophile Renderer</Info><Url>https://github.com/tzungli/roop2</Url><ImageUri>/app-icon.jpg</ImageUri>",
            ),
            "Model" => soap_ok(
                "Model",
                URN,
                "<Name>rooPlayer OpenHome Receiver</Name><Info>Bit-Perfect Network Renderer</Info><Url>https://github.com/tzungli/roop2</Url><ImageUri>/app-icon.jpg</ImageUri>",
            ),
            "Product" => soap_ok(
                "Product",
                URN,
                &format!(
                    "<Room>{n}</Room><Name>{n}</Name><Info>rooPlayer</Info><Url>https://github.com/tzungli/roop2</Url><ImageUri>/app-icon.jpg</ImageUri>",
                    n = xml_escape(&name)
                ),
            ),
            "Standby" => {
                let sb = self.media.read().map(|m| m.oh_standby).unwrap_or(false);
                soap_ok("Standby", URN, &format!("<Value>{}</Value>", if sb { 1 } else { 0 }))
            }
            "SetStandby" => {
                let v = extract_xml_tag_text(body, "Value").unwrap_or_default();
                let sb = v == "1" || v.eq_ignore_ascii_case("true");
                if let Ok(mut m) = self.media.write() {
                    m.oh_standby = sb;
                }
                if sb {
                    self.emit(DlnaReceiverEvent::Stop);
                }
                soap_ok("SetStandby", URN, "")
            }
            "SourceCount" => soap_ok("SourceCount", URN, "<Value>1</Value>"),
            "SourceXml" => soap_ok(
                "SourceXml",
                URN,
                &format!("<Value>{}</Value>", xml_escape(src_xml)),
            ),
            "SourceIndex" => soap_ok("SourceIndex", URN, "<Value>0</Value>"),
            "SetSourceIndex" => soap_ok("SetSourceIndex", URN, ""),
            "Source" => soap_ok(
                "Source",
                URN,
                "<SystemName>Playlist</SystemName><Type>Playlist</Type><Name>Playlist</Name><Visible>true</Visible>",
            ),
            "Attributes" => soap_ok("Attributes", URN, "<Value>Info Time Volume</Value>"),
            _ => soap_ok(&action, URN, ""),
        }
    }

    fn handle_oh_playlist_soap(
        &self,
        soap_action: Option<&str>,
        body: &str,
    ) -> (u16, &'static str, String) {
        const URN: &str = "urn:av-openhome-org:service:Playlist:1";
        let action = extract_soap_action(soap_action, body);
        match action.as_str() {
            "Insert" => {
                let after_id: u32 = extract_xml_tag_text(body, "AfterId")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let uri = xml_unescape(&extract_xml_tag_text(body, "Uri").unwrap_or_default());
                let metadata = xml_unescape(&extract_xml_tag_text(body, "Metadata").unwrap_or_default());
                let mut new_id = 1u32;
                if let Ok(mut m) = self.media.write() {
                    m.oh_next_id = m.oh_next_id.saturating_add(1).max(1);
                    new_id = m.oh_next_id;
                    let trk = OpenHomeTrack {
                        id: new_id,
                        uri,
                        metadata,
                    };
                    if after_id == 0 {
                        m.oh_playlist.insert(0, trk);
                    } else if let Some(pos) = m.oh_playlist.iter().position(|t| t.id == after_id) {
                        m.oh_playlist.insert(pos + 1, trk);
                    } else {
                        m.oh_playlist.push(trk);
                    }
                    m.oh_token = m.oh_token.wrapping_add(1);
                }
                soap_ok("Insert", URN, &format!("<NewId>{}</NewId>", new_id))
            }
            "DeleteId" => {
                let id: u32 = extract_xml_tag_text(body, "Value")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                if let Ok(mut m) = self.media.write() {
                    m.oh_playlist.retain(|t| t.id != id);
                    if m.oh_current_id == id {
                        m.oh_current_id = 0;
                    }
                    m.oh_token = m.oh_token.wrapping_add(1);
                }
                soap_ok("DeleteId", URN, "")
            }
            "DeleteAll" => {
                if let Ok(mut m) = self.media.write() {
                    m.oh_playlist.clear();
                    m.oh_current_id = 0;
                    m.oh_token = m.oh_token.wrapping_add(1);
                }
                if let Ok(mut st) = self.status.write() {
                    st.transport_state = "STOPPED".to_string();
                    st.streaming = false;
                }
                self.emit(DlnaReceiverEvent::Stop);
                soap_ok("DeleteAll", URN, "")
            }
            "IdArray" => {
                let (token, bytes) = self
                    .media
                    .read()
                    .map(|m| {
                        let mut b = Vec::with_capacity(m.oh_playlist.len() * 4);
                        for t in &m.oh_playlist {
                            b.extend_from_slice(&t.id.to_be_bytes());
                        }
                        (m.oh_token, b)
                    })
                    .unwrap_or((0, Vec::new()));
                soap_ok(
                    "IdArray",
                    URN,
                    &format!(
                        "<Token>{}</Token><Array>{}</Array>",
                        token,
                        encode_base64(&bytes)
                    ),
                )
            }
            "Read" => {
                let id: u32 = extract_xml_tag_text(body, "Id")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let found = self
                    .media
                    .read()
                    .ok()
                    .and_then(|m| m.oh_playlist.iter().find(|t| t.id == id).cloned());
                let (u, md) = found
                    .map(|t| (t.uri, t.metadata))
                    .unwrap_or_default();
                soap_ok(
                    "Read",
                    URN,
                    &format!(
                        "<Uri>{}</Uri><Metadata>{}</Metadata>",
                        xml_escape(&u),
                        xml_escape(&md)
                    ),
                )
            }
            "ReadList" => {
                let id_list = extract_xml_tag_text(body, "IdList").unwrap_or_default();
                let req_ids: Vec<u32> = id_list
                    .split_whitespace()
                    .filter_map(|s| s.parse::<u32>().ok())
                    .collect();
                let mut inner = String::from("<TrackList>");
                if let Ok(m) = self.media.read() {
                    for id in req_ids {
                        if let Some(t) = m.oh_playlist.iter().find(|x| x.id == id) {
                            inner.push_str(&format!(
                                "<Entry><Id>{}</Id><Uri>{}</Uri><Metadata>{}</Metadata></Entry>",
                                t.id,
                                xml_escape(&t.uri),
                                xml_escape(&t.metadata)
                            ));
                        }
                    }
                }
                inner.push_str("</TrackList>");
                soap_ok(
                    "ReadList",
                    URN,
                    &format!("<TrackList>{}</TrackList>", xml_escape(&inner)),
                )
            }
            "SeekId" => {
                let id: u32 = extract_xml_tag_text(body, "Value")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let target = self
                    .media
                    .read()
                    .ok()
                    .and_then(|m| m.oh_playlist.iter().find(|t| t.id == id).cloned());
                if let Some(t) = target {
                    self.load_oh_track(&t, true);
                }
                soap_ok("SeekId", URN, "")
            }
            "SeekIndex" => {
                let idx: usize = extract_xml_tag_text(body, "Value")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                let target = self
                    .media
                    .read()
                    .ok()
                    .and_then(|m| m.oh_playlist.get(idx).cloned());
                if let Some(t) = target {
                    self.load_oh_track(&t, true);
                }
                soap_ok("SeekIndex", URN, "")
            }
            "Play" => {
                let cur_state = self
                    .status
                    .read()
                    .map(|s| s.transport_state.clone())
                    .unwrap_or_default();
                let cur_sid = self.status.read().map(|s| s.session_id).unwrap_or(0);
                if cur_state == "PAUSED_PLAYBACK" && cur_sid > 0 {
                    if let Ok(mut st) = self.status.write() {
                        st.transport_state = "PLAYING".to_string();
                    }
                    self.emit(DlnaReceiverEvent::Play { session_id: cur_sid });
                } else {
                    let target = self.media.read().ok().and_then(|m| {
                        m.oh_playlist
                            .iter()
                            .find(|t| t.id == m.oh_current_id)
                            .or_else(|| m.oh_playlist.first())
                            .cloned()
                    });
                    if let Some(t) = target {
                        self.load_oh_track(&t, true);
                    }
                }
                soap_ok("Play", URN, "")
            }
            "Pause" => {
                if let Ok(mut st) = self.status.write() {
                    st.transport_state = "PAUSED_PLAYBACK".to_string();
                }
                self.emit(DlnaReceiverEvent::Pause);
                soap_ok("Pause", URN, "")
            }
            "Stop" => {
                if let Ok(mut st) = self.status.write() {
                    st.transport_state = "STOPPED".to_string();
                    st.streaming = false;
                }
                self.emit(DlnaReceiverEvent::Stop);
                soap_ok("Stop", URN, "")
            }
            "Next" => {
                let next_trk = self.media.read().ok().and_then(|m| {
                    let pos = m.oh_playlist.iter().position(|t| t.id == m.oh_current_id)?;
                    m.oh_playlist.get(pos + 1).cloned()
                });
                if let Some(t) = next_trk {
                    self.load_oh_track(&t, true);
                }
                soap_ok("Next", URN, "")
            }
            "Previous" => {
                let prev_trk = self.media.read().ok().and_then(|m| {
                    let pos = m.oh_playlist.iter().position(|t| t.id == m.oh_current_id)?;
                    if pos > 0 {
                        m.oh_playlist.get(pos - 1).cloned()
                    } else {
                        None
                    }
                });
                if let Some(t) = prev_trk {
                    self.load_oh_track(&t, true);
                }
                soap_ok("Previous", URN, "")
            }
            "SeekSecondAbsolute" => {
                let sec: f64 = extract_xml_tag_text(body, "Value")
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0.0);
                self.emit(DlnaReceiverEvent::Seek { seconds: sec });
                soap_ok("SeekSecondAbsolute", URN, "")
            }
            "TransportState" => {
                let st = self
                    .status
                    .read()
                    .map(|s| match s.transport_state.as_str() {
                        "PLAYING" => "Playing",
                        "PAUSED_PLAYBACK" => "Paused",
                        "TRANSITIONING" => "Buffering",
                        _ => "Stopped",
                    })
                    .unwrap_or("Stopped");
                soap_ok("TransportState", URN, &format!("<Value>{}</Value>", st))
            }
            "Id" => {
                let id = self.media.read().map(|m| m.oh_current_id).unwrap_or(0);
                soap_ok("Id", URN, &format!("<Value>{}</Value>", id))
            }
            "TracksMax" => soap_ok("TracksMax", URN, "<Value>1000</Value>"),
            "ProtocolInfo" => soap_ok(
                "ProtocolInfo",
                URN,
                &format!("<Value>{}</Value>", xml_escape(SINK_PROTOCOL_INFO)),
            ),
            "Repeat" | "Shuffle" => soap_ok(&action, URN, "<Value>0</Value>"),
            "SetRepeat" | "SetShuffle" => soap_ok(&action, URN, ""),
            _ => soap_ok(&action, URN, ""),
        }
    }

    fn handle_oh_time_soap(
        &self,
        soap_action: Option<&str>,
        body: &str,
    ) -> (u16, &'static str, String) {
        const URN: &str = "urn:av-openhome-org:service:Time:1";
        let action = extract_soap_action(soap_action, body);
        let (dur, sec) = self
            .media
            .read()
            .map(|m| (m.duration_sec.max(0.0) as u64, m.position_sec.max(0.0) as u64))
            .unwrap_or((0, 0));
        match action.as_str() {
            "Time" => soap_ok(
                "Time",
                URN,
                &format!(
                    "<TrackCount>1</TrackCount><Duration>{}</Duration><Seconds>{}</Seconds>",
                    dur, sec
                ),
            ),
            _ => soap_ok(&action, URN, ""),
        }
    }

    fn handle_oh_info_soap(
        &self,
        soap_action: Option<&str>,
        body: &str,
    ) -> (u16, &'static str, String) {
        const URN: &str = "urn:av-openhome-org:service:Info:1";
        let action = extract_soap_action(soap_action, body);
        let (uri, meta, dur) = self
            .media
            .read()
            .map(|m| (m.current_uri.clone(), m.current_metadata.clone(), m.duration_sec.max(0.0) as u64))
            .unwrap_or_default();
        match action.as_str() {
            "Counters" => soap_ok(
                "Counters",
                URN,
                "<TrackCount>1</TrackCount><DetailsCount>1</DetailsCount><MetatextCount>0</MetatextCount>",
            ),
            "Track" => soap_ok(
                "Track",
                URN,
                &format!(
                    "<Uri>{}</Uri><Metadata>{}</Metadata>",
                    xml_escape(&uri),
                    xml_escape(&meta)
                ),
            ),
            "Details" => soap_ok(
                "Details",
                URN,
                &format!(
                    "<Duration>{}</Duration><BitRate>0</BitRate><BitDepth>24</BitDepth><SampleRate>44100</SampleRate><Lossless>true</Lossless><CodecName>PCM</CodecName>",
                    dur
                ),
            ),
            "Metatext" => soap_ok("Metatext", URN, "<Value></Value>"),
            _ => soap_ok(&action, URN, ""),
        }
    }

    fn handle_oh_volume_soap(
        &self,
        soap_action: Option<&str>,
        body: &str,
    ) -> (u16, &'static str, String) {
        const URN: &str = "urn:av-openhome-org:service:Volume:1";
        let action = extract_soap_action(soap_action, body);
        match action.as_str() {
            "Characteristics" => soap_ok(
                "Characteristics",
                URN,
                "<VolumeMax>100</VolumeMax><VolumeUnity>100</VolumeUnity><VolumeSteps>100</VolumeSteps><VolumeMilliDbPerStep>500</VolumeMilliDbPerStep><BalanceMax>0</BalanceMax><FadeMax>0</FadeMax>",
            ),
            "Volume" => {
                let v = self.status.read().map(|s| s.volume).unwrap_or(100);
                soap_ok("Volume", URN, &format!("<Value>{}</Value>", v))
            }
            "SetVolume" => {
                let v = extract_xml_tag_text(body, "Value")
                    .and_then(|s| s.parse::<u32>().ok())
                    .unwrap_or(100)
                    .min(100);
                if let Ok(mut st) = self.status.write() {
                    st.volume = v;
                }
                self.emit(DlnaReceiverEvent::Volume { volume: v });
                soap_ok("SetVolume", URN, "")
            }
            "VolumeInc" => {
                let mut v = self.status.read().map(|s| s.volume).unwrap_or(100);
                v = (v + 2).min(100);
                if let Ok(mut st) = self.status.write() {
                    st.volume = v;
                }
                self.emit(DlnaReceiverEvent::Volume { volume: v });
                soap_ok("VolumeInc", URN, "")
            }
            "VolumeDec" => {
                let mut v = self.status.read().map(|s| s.volume).unwrap_or(100);
                v = v.saturating_sub(2);
                if let Ok(mut st) = self.status.write() {
                    st.volume = v;
                }
                self.emit(DlnaReceiverEvent::Volume { volume: v });
                soap_ok("VolumeDec", URN, "")
            }
            "Mute" => {
                let m = self.media.read().map(|m| m.muted).unwrap_or(false);
                soap_ok("Mute", URN, &format!("<Value>{}</Value>", if m { 1 } else { 0 }))
            }
            "SetMute" => {
                let raw = extract_xml_tag_text(body, "Value").unwrap_or_default();
                let muted = raw == "1" || raw.eq_ignore_ascii_case("true");
                if let Ok(mut m) = self.media.write() {
                    m.muted = muted;
                }
                self.emit(DlnaReceiverEvent::Mute { muted });
                soap_ok("SetMute", URN, "")
            }
            "VolumeLimit" => soap_ok("VolumeLimit", URN, "<Value>100</Value>"),
            "Balance" | "Fade" => soap_ok(&action, URN, "<Value>0</Value>"),
            _ => soap_ok(&action, URN, ""),
        }
    }
}

fn encode_base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 0x3F) as usize] as char);
        out.push(TABLE[((n >> 12) & 0x3F) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 0x3F) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 0x3F) as usize] as char
        } else {
            '='
        });
    }
    out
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
    detect_primary_lan_ipv4().unwrap_or(Ipv4Addr::LOCALHOST)
}

fn select_advertise_ipv4_interfaces() -> Vec<Ipv4Addr> {
    let all = list_local_ipv4_interfaces();
    let primary = detect_primary_lan_ipv4();
    let mut out: Vec<Ipv4Addr> = Vec::new();
    if let Some(p) = primary {
        out.push(p);
    }
    for &ip in &all {
        if !is_cgnat_ipv4(ip) && !out.contains(&ip) {
            out.push(ip);
        }
    }
    if out.is_empty() {
        for &ip in &all {
            if !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    if out.is_empty() {
        out.push(detect_primary_ipv4());
    }
    out
}

fn pick_matching_local_ip(advertise_ips: &[Ipv4Addr], remote_ip: IpAddr) -> Ipv4Addr {
    if advertise_ips.is_empty() {
        return detect_primary_ipv4();
    }
    if let IpAddr::V4(rem) = remote_ip {
        let r = rem.octets();
        // Prefer same /24 subnet, then /16, then /8
        if let Some(&ip) = advertise_ips.iter().find(|ip| ip.octets()[..3] == r[..3]) {
            return ip;
        }
        if let Some(&ip) = advertise_ips.iter().find(|ip| ip.octets()[..2] == r[..2]) {
            return ip;
        }
        if let Some(&ip) = advertise_ips.iter().find(|ip| ip.octets()[0] == r[0]) {
            return ip;
        }
    }
    advertise_ips[0]
}

fn ssdp_service_targets() -> [(&'static str, String); 11] {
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
        (
            "urn:schemas-upnp-org:service:ConnectionManager:1",
            format!("{}::urn:schemas-upnp-org:service:ConnectionManager:1", DLNA_RX_UDN),
        ),
        (
            "urn:av-openhome-org:service:Product:1",
            format!("{}::urn:av-openhome-org:service:Product:1", DLNA_RX_UDN),
        ),
        (
            "urn:av-openhome-org:service:Playlist:1",
            format!("{}::urn:av-openhome-org:service:Playlist:1", DLNA_RX_UDN),
        ),
        (
            "urn:av-openhome-org:service:Time:1",
            format!("{}::urn:av-openhome-org:service:Time:1", DLNA_RX_UDN),
        ),
        (
            "urn:av-openhome-org:service:Info:1",
            format!("{}::urn:av-openhome-org:service:Info:1", DLNA_RX_UDN),
        ),
        (
            "urn:av-openhome-org:service:Volume:1",
            format!("{}::urn:av-openhome-org:service:Volume:1", DLNA_RX_UDN),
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

fn send_ssdp_announcements(
    sock: &UdpSocket,
    advertise_ips: &[Ipv4Addr],
    port: u16,
    nts: &str,
) {
    let ssdp_dest = SocketAddr::V4(SocketAddrV4::new(SSDP_ADDR, SSDP_PORT));
    let targets = ssdp_service_targets();
    for &iface_ip in advertise_ips {
        if !iface_ip.is_loopback() && !iface_ip.is_unspecified() {
            let _ = socket2::SockRef::from(sock).set_multicast_if_v4(&iface_ip);
        }
        let location = format!("http://{}:{}/dlna-rx/device.xml", iface_ip, port);
        for (nt, usn) in &targets {
            let pkt = build_ssdp_notify(&location, nt, usn, nts);
            let _ = sock.send_to(pkt.as_bytes(), ssdp_dest);
        }
    }
}

fn spawn_ssdp_responder(advertise_ips: Vec<Ipv4Addr>, port: u16, stop_flag: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        let Ok(sock2) = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)) else {
            return;
        };
        let _ = sock2.set_reuse_address(true);
        #[cfg(not(target_os = "windows"))]
        let _ = sock2.set_reuse_port(true);

        let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, SSDP_PORT);
        let bound_1900 = sock2.bind(&bind_addr.into()).is_ok();
        if !bound_1900 {
            push_dlna_diag(
                "WARN",
                "DLNA SSDP responder could not bind UDP :1900; using outbound announce fallback",
            );
            tracing::warn!("DLNA SSDP responder could not bind port 1900; falling back to outbound announce only");
            let fallback = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 0);
            if sock2.bind(&fallback.into()).is_err() {
                return;
            }
        }
        let _ = sock2.set_multicast_ttl_v4(4);
        let _ = sock2.set_multicast_loop_v4(true);
        if let Some(&first_ip) = advertise_ips.first() {
            if !first_ip.is_loopback() && !first_ip.is_unspecified() {
                let _ = sock2.set_multicast_if_v4(&first_ip);
            }
        }
        let sock: UdpSocket = sock2.into();
        let _ = sock.join_multicast_v4(&SSDP_ADDR, &Ipv4Addr::UNSPECIFIED);
        for &ip in &advertise_ips {
            let _ = sock.join_multicast_v4(&SSDP_ADDR, &ip);
        }
        let _ = sock.set_read_timeout(Some(Duration::from_millis(400)));

        let targets = ssdp_service_targets();

        // Startup burst (3 announcements) improves reliability over lossy Wi-Fi multicast
        for attempt in 0..3 {
            if stop_flag.load(Ordering::Relaxed) {
                break;
            }
            send_ssdp_announcements(&sock, &advertise_ips, port, "ssdp:alive");
            if attempt < 2 {
                std::thread::sleep(Duration::from_millis(250));
            }
        }

        let mut last_alive = Instant::now();
        let mut buf = [0u8; 2048];
        let mut seen_peers: std::collections::HashSet<IpAddr> = std::collections::HashSet::new();

        while !stop_flag.load(Ordering::Relaxed) {
            if last_alive.elapsed() >= Duration::from_secs(30) {
                send_ssdp_announcements(&sock, &advertise_ips, port, "ssdp:alive");
                last_alive = Instant::now();
            }
            if let Ok((len, src)) = sock.recv_from(&mut buf) {
                let text = String::from_utf8_lossy(&buf[..len]);
                let first_line = text.trim_start().lines().next().unwrap_or("");
                if !first_line.to_ascii_uppercase().starts_with("M-SEARCH") {
                    continue;
                }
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
                let reply_ip = pick_matching_local_ip(&advertise_ips, src.ip());
                let location = format!("http://{}:{}/dlna-rx/device.xml", reply_ip, port);
                let mut matched = false;
                for (nt, usn) in &targets {
                    if st_lower == "ssdp:all" || nt.eq_ignore_ascii_case(&st_req) {
                        let resp = build_ssdp_msearch_response(&location, nt, usn);
                        let _ = sock.send_to(resp.as_bytes(), src);
                        matched = true;
                    }
                }
                if matched && seen_peers.len() < 64 && seen_peers.insert(src.ip()) {
                    push_dlna_diag(
                        "INFO",
                        format!(
                            "DLNA receiver answered M-SEARCH (ST={}) from {} with LOCATION={}",
                            st_req, src, location
                        ),
                    );
                }
            }
        }

        // Send ssdp:byebye on stop so control points immediately remove rooPlayer
        send_ssdp_announcements(&sock, &advertise_ips, port, "ssdp:byebye");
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
    if open_end > 0 && after_open.as_bytes()[open_end - 1] == b'/' {
        return Some(String::new());
    }
    let content_start = start_idx + open_prefix.len() + open_end + 1;
    let close_tag = format!("</{}>", tag);
    let content_rel_end = xml[content_start..].find(&close_tag)?;
    let raw = &xml[content_start..content_start + content_rel_end];
    let trimmed = raw.trim();
    if let Some(inner) = trimmed
        .strip_prefix("<![CDATA[")
        .and_then(|s| s.strip_suffix("]]>"))
    {
        return Some(inner.to_string());
    }
    Some(raw.to_string())
}

pub fn parse_hhmmss_seconds(s: &str) -> f64 {
    parse_duration_hhmmss(s)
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

pub fn build_device_xml(friendly_name: &str) -> String {
    format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
<root xmlns=\"urn:schemas-upnp-org:device-1-0\" xmlns:dlna=\"urn:schemas-dlna-org:device-1-0\">\
  <specVersion><major>1</major><minor>0</minor></specVersion>\
  <device>\
    <deviceType>urn:schemas-upnp-org:device:MediaRenderer:1</deviceType>\
    <friendlyName>{name}</friendlyName>\
    <manufacturer>rooPlayer</manufacturer>\
    <modelName>rooPlayer DLNA Receiver</modelName>\
    <modelNumber>1.0</modelNumber>\
    <UDN>{udn}</UDN>\
    <dlna:X_DLNADOC>DMR-1.50</dlna:X_DLNADOC>\
    <iconList>\
      <icon>\
        <mimetype>image/jpeg</mimetype>\
        <width>360</width>\
        <height>360</height>\
        <depth>24</depth>\
        <url>/app-icon.jpg</url>\
      </icon>\
    </iconList>\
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
      <service>\
        <serviceType>urn:av-openhome-org:service:Product:1</serviceType>\
        <serviceId>urn:av-openhome-org:serviceId:Product</serviceId>\
        <SCPDURL>/dlna-rx/scpd/OhProduct.xml</SCPDURL>\
        <controlURL>/dlna-rx/control/oh-product</controlURL>\
        <eventSubURL>/dlna-rx/event/oh-product</eventSubURL>\
      </service>\
      <service>\
        <serviceType>urn:av-openhome-org:service:Playlist:1</serviceType>\
        <serviceId>urn:av-openhome-org:serviceId:Playlist</serviceId>\
        <SCPDURL>/dlna-rx/scpd/OhPlaylist.xml</SCPDURL>\
        <controlURL>/dlna-rx/control/oh-playlist</controlURL>\
        <eventSubURL>/dlna-rx/event/oh-playlist</eventSubURL>\
      </service>\
      <service>\
        <serviceType>urn:av-openhome-org:service:Time:1</serviceType>\
        <serviceId>urn:av-openhome-org:serviceId:Time</serviceId>\
        <SCPDURL>/dlna-rx/scpd/OhTime.xml</SCPDURL>\
        <controlURL>/dlna-rx/control/oh-time</controlURL>\
        <eventSubURL>/dlna-rx/event/oh-time</eventSubURL>\
      </service>\
      <service>\
        <serviceType>urn:av-openhome-org:service:Info:1</serviceType>\
        <serviceId>urn:av-openhome-org:serviceId:Info</serviceId>\
        <SCPDURL>/dlna-rx/scpd/OhInfo.xml</SCPDURL>\
        <controlURL>/dlna-rx/control/oh-info</controlURL>\
        <eventSubURL>/dlna-rx/event/oh-info</eventSubURL>\
      </service>\
      <service>\
        <serviceType>urn:av-openhome-org:service:Volume:1</serviceType>\
        <serviceId>urn:av-openhome-org:serviceId:Volume</serviceId>\
        <SCPDURL>/dlna-rx/scpd/OhVolume.xml</SCPDURL>\
        <controlURL>/dlna-rx/control/oh-volume</controlURL>\
        <eventSubURL>/dlna-rx/event/oh-volume</eventSubURL>\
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
    <action>
      <name>SetAVTransportURI</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
        <argument><name>CurrentURI</name><direction>in</direction><relatedStateVariable>AVTransportURI</relatedStateVariable></argument>
        <argument><name>CurrentURIMetaData</name><direction>in</direction><relatedStateVariable>AVTransportURIMetaData</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>SetNextAVTransportURI</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
        <argument><name>NextURI</name><direction>in</direction><relatedStateVariable>NextAVTransportURI</relatedStateVariable></argument>
        <argument><name>NextURIMetaData</name><direction>in</direction><relatedStateVariable>NextAVTransportURIMetaData</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>GetMediaInfo</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
        <argument><name>NrTracks</name><direction>out</direction><relatedStateVariable>NumberOfTracks</relatedStateVariable></argument>
        <argument><name>MediaDuration</name><direction>out</direction><relatedStateVariable>CurrentMediaDuration</relatedStateVariable></argument>
        <argument><name>CurrentURI</name><direction>out</direction><relatedStateVariable>AVTransportURI</relatedStateVariable></argument>
        <argument><name>CurrentURIMetaData</name><direction>out</direction><relatedStateVariable>AVTransportURIMetaData</relatedStateVariable></argument>
        <argument><name>NextURI</name><direction>out</direction><relatedStateVariable>NextAVTransportURI</relatedStateVariable></argument>
        <argument><name>NextURIMetaData</name><direction>out</direction><relatedStateVariable>NextAVTransportURIMetaData</relatedStateVariable></argument>
        <argument><name>PlayMedium</name><direction>out</direction><relatedStateVariable>PlaybackStorageMedium</relatedStateVariable></argument>
        <argument><name>RecordMedium</name><direction>out</direction><relatedStateVariable>RecordStorageMedium</relatedStateVariable></argument>
        <argument><name>WriteStatus</name><direction>out</direction><relatedStateVariable>RecordMediumWriteStatus</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>GetTransportInfo</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
        <argument><name>CurrentTransportState</name><direction>out</direction><relatedStateVariable>TransportState</relatedStateVariable></argument>
        <argument><name>CurrentTransportStatus</name><direction>out</direction><relatedStateVariable>TransportStatus</relatedStateVariable></argument>
        <argument><name>CurrentSpeed</name><direction>out</direction><relatedStateVariable>TransportPlaySpeed</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>GetPositionInfo</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
        <argument><name>Track</name><direction>out</direction><relatedStateVariable>CurrentTrack</relatedStateVariable></argument>
        <argument><name>TrackDuration</name><direction>out</direction><relatedStateVariable>CurrentTrackDuration</relatedStateVariable></argument>
        <argument><name>TrackMetaData</name><direction>out</direction><relatedStateVariable>CurrentTrackMetaData</relatedStateVariable></argument>
        <argument><name>TrackURI</name><direction>out</direction><relatedStateVariable>CurrentTrackURI</relatedStateVariable></argument>
        <argument><name>RelTime</name><direction>out</direction><relatedStateVariable>RelativeTimePosition</relatedStateVariable></argument>
        <argument><name>AbsTime</name><direction>out</direction><relatedStateVariable>AbsoluteTimePosition</relatedStateVariable></argument>
        <argument><name>RelCount</name><direction>out</direction><relatedStateVariable>RelativeCounterPosition</relatedStateVariable></argument>
        <argument><name>AbsCount</name><direction>out</direction><relatedStateVariable>AbsoluteCounterPosition</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>GetDeviceCapabilities</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
        <argument><name>PlayMedia</name><direction>out</direction><relatedStateVariable>PossiblePlaybackStorageMedia</relatedStateVariable></argument>
        <argument><name>RecMedia</name><direction>out</direction><relatedStateVariable>PossibleRecordStorageMedia</relatedStateVariable></argument>
        <argument><name>RecQualityModes</name><direction>out</direction><relatedStateVariable>PossibleRecordQualityModes</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>GetTransportSettings</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
        <argument><name>PlayMode</name><direction>out</direction><relatedStateVariable>CurrentPlayMode</relatedStateVariable></argument>
        <argument><name>RecQualityMode</name><direction>out</direction><relatedStateVariable>CurrentRecordQualityMode</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>GetCurrentTransportActions</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
        <argument><name>Actions</name><direction>out</direction><relatedStateVariable>CurrentTransportActions</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>Stop</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>Play</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
        <argument><name>Speed</name><direction>in</direction><relatedStateVariable>TransportPlaySpeed</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>Pause</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>Seek</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
        <argument><name>Unit</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_SeekMode</relatedStateVariable></argument>
        <argument><name>Target</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_SeekTarget</relatedStateVariable></argument>
      </argumentList>
    </action>
  </actionList>
  <serviceStateTable>
    <stateVariable sendEvents="yes"><name>LastChange</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>A_ARG_TYPE_InstanceID</name><dataType>ui4</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>A_ARG_TYPE_SeekMode</name><dataType>string</dataType><allowedValueList><allowedValue>REL_TIME</allowedValue><allowedValue>ABS_TIME</allowedValue></allowedValueList></stateVariable>
    <stateVariable sendEvents="no"><name>A_ARG_TYPE_SeekTarget</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>TransportState</name><dataType>string</dataType><allowedValueList><allowedValue>STOPPED</allowedValue><allowedValue>PLAYING</allowedValue><allowedValue>PAUSED_PLAYBACK</allowedValue><allowedValue>TRANSITIONING</allowedValue><allowedValue>NO_MEDIA_PRESENT</allowedValue></allowedValueList></stateVariable>
    <stateVariable sendEvents="no"><name>TransportStatus</name><dataType>string</dataType><allowedValueList><allowedValue>OK</allowedValue><allowedValue>ERROR_OCCURRED</allowedValue></allowedValueList></stateVariable>
    <stateVariable sendEvents="no"><name>TransportPlaySpeed</name><dataType>string</dataType><allowedValueList><allowedValue>1</allowedValue></allowedValueList></stateVariable>
    <stateVariable sendEvents="no"><name>CurrentPlayMode</name><dataType>string</dataType><defaultValue>NORMAL</defaultValue><allowedValueList><allowedValue>NORMAL</allowedValue></allowedValueList></stateVariable>
    <stateVariable sendEvents="no"><name>CurrentRecordQualityMode</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>CurrentTransportActions</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>PlaybackStorageMedium</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>RecordStorageMedium</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>RecordMediumWriteStatus</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>PossiblePlaybackStorageMedia</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>PossibleRecordStorageMedia</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>PossibleRecordQualityModes</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>NumberOfTracks</name><dataType>ui4</dataType><allowedValueRange><minimum>0</minimum><maximum>1</maximum></allowedValueRange></stateVariable>
    <stateVariable sendEvents="no"><name>CurrentTrack</name><dataType>ui4</dataType><allowedValueRange><minimum>0</minimum><maximum>1</maximum><step>1</step></allowedValueRange></stateVariable>
    <stateVariable sendEvents="no"><name>CurrentTrackDuration</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>CurrentMediaDuration</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>CurrentTrackMetaData</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>CurrentTrackURI</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>AVTransportURI</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>AVTransportURIMetaData</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>NextAVTransportURI</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>NextAVTransportURIMetaData</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>RelativeTimePosition</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>AbsoluteTimePosition</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>RelativeCounterPosition</name><dataType>i4</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>AbsoluteCounterPosition</name><dataType>i4</dataType></stateVariable>
  </serviceStateTable>
</scpd>"#;

const SCPD_RENDERING_CONTROL: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<scpd xmlns="urn:schemas-upnp-org:service-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <actionList>
    <action>
      <name>GetVolume</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
        <argument><name>Channel</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_Channel</relatedStateVariable></argument>
        <argument><name>CurrentVolume</name><direction>out</direction><relatedStateVariable>Volume</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>SetVolume</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
        <argument><name>Channel</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_Channel</relatedStateVariable></argument>
        <argument><name>DesiredVolume</name><direction>in</direction><relatedStateVariable>Volume</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>GetMute</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
        <argument><name>Channel</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_Channel</relatedStateVariable></argument>
        <argument><name>CurrentMute</name><direction>out</direction><relatedStateVariable>Mute</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>SetMute</name>
      <argumentList>
        <argument><name>InstanceID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_InstanceID</relatedStateVariable></argument>
        <argument><name>Channel</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_Channel</relatedStateVariable></argument>
        <argument><name>DesiredMute</name><direction>in</direction><relatedStateVariable>Mute</relatedStateVariable></argument>
      </argumentList>
    </action>
  </actionList>
  <serviceStateTable>
    <stateVariable sendEvents="yes"><name>LastChange</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>A_ARG_TYPE_InstanceID</name><dataType>ui4</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>A_ARG_TYPE_Channel</name><dataType>string</dataType><allowedValueList><allowedValue>Master</allowedValue></allowedValueList></stateVariable>
    <stateVariable sendEvents="no"><name>Volume</name><dataType>ui2</dataType><allowedValueRange><minimum>0</minimum><maximum>100</maximum><step>1</step></allowedValueRange></stateVariable>
    <stateVariable sendEvents="no"><name>Mute</name><dataType>boolean</dataType></stateVariable>
  </serviceStateTable>
</scpd>"#;

const SCPD_CONNECTION_MANAGER: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<scpd xmlns="urn:schemas-upnp-org:service-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <actionList>
    <action>
      <name>GetProtocolInfo</name>
      <argumentList>
        <argument><name>Source</name><direction>out</direction><relatedStateVariable>SourceProtocolInfo</relatedStateVariable></argument>
        <argument><name>Sink</name><direction>out</direction><relatedStateVariable>SinkProtocolInfo</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>GetCurrentConnectionIDs</name>
      <argumentList>
        <argument><name>ConnectionIDs</name><direction>out</direction><relatedStateVariable>CurrentConnectionIDs</relatedStateVariable></argument>
      </argumentList>
    </action>
    <action>
      <name>GetCurrentConnectionInfo</name>
      <argumentList>
        <argument><name>ConnectionID</name><direction>in</direction><relatedStateVariable>A_ARG_TYPE_ConnectionID</relatedStateVariable></argument>
        <argument><name>RcsID</name><direction>out</direction><relatedStateVariable>A_ARG_TYPE_RcsID</relatedStateVariable></argument>
        <argument><name>AVTransportID</name><direction>out</direction><relatedStateVariable>A_ARG_TYPE_AVTransportID</relatedStateVariable></argument>
        <argument><name>ProtocolInfo</name><direction>out</direction><relatedStateVariable>A_ARG_TYPE_ProtocolInfo</relatedStateVariable></argument>
        <argument><name>PeerConnectionManager</name><direction>out</direction><relatedStateVariable>A_ARG_TYPE_ConnectionManager</relatedStateVariable></argument>
        <argument><name>PeerConnectionID</name><direction>out</direction><relatedStateVariable>A_ARG_TYPE_ConnectionID</relatedStateVariable></argument>
        <argument><name>Direction</name><direction>out</direction><relatedStateVariable>A_ARG_TYPE_Direction</relatedStateVariable></argument>
        <argument><name>Status</name><direction>out</direction><relatedStateVariable>A_ARG_TYPE_ConnectionStatus</relatedStateVariable></argument>
      </argumentList>
    </action>
  </actionList>
  <serviceStateTable>
    <stateVariable sendEvents="yes"><name>SourceProtocolInfo</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="yes"><name>SinkProtocolInfo</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="yes"><name>CurrentConnectionIDs</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>A_ARG_TYPE_ConnectionStatus</name><dataType>string</dataType><allowedValueList><allowedValue>OK</allowedValue><allowedValue>ContentFormatMismatch</allowedValue><allowedValue>InsufficientBandwidth</allowedValue><allowedValue>UnreliableChannel</allowedValue><allowedValue>Unknown</allowedValue></allowedValueList></stateVariable>
    <stateVariable sendEvents="no"><name>A_ARG_TYPE_ConnectionManager</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>A_ARG_TYPE_Direction</name><dataType>string</dataType><allowedValueList><allowedValue>Input</allowedValue><allowedValue>Output</allowedValue></allowedValueList></stateVariable>
    <stateVariable sendEvents="no"><name>A_ARG_TYPE_ProtocolInfo</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>A_ARG_TYPE_ConnectionID</name><dataType>i4</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>A_ARG_TYPE_AVTransportID</name><dataType>i4</dataType></stateVariable>
    <stateVariable sendEvents="no"><name>A_ARG_TYPE_RcsID</name><dataType>i4</dataType></stateVariable>
  </serviceStateTable>
</scpd>"#;

const SCPD_OH_PRODUCT: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<scpd xmlns="urn:schemas-upnp-org:service-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <actionList>
    <action><name>Manufacturer</name></action>
    <action><name>Model</name></action>
    <action><name>Product</name></action>
    <action><name>Standby</name></action>
    <action><name>SetStandby</name></action>
    <action><name>SourceCount</name></action>
    <action><name>SourceXml</name></action>
    <action><name>SourceIndex</name></action>
    <action><name>SetSourceIndex</name></action>
    <action><name>Source</name></action>
    <action><name>Attributes</name></action>
  </actionList>
  <serviceStateTable>
    <stateVariable sendEvents="yes"><name>Standby</name><dataType>boolean</dataType></stateVariable>
    <stateVariable sendEvents="yes"><name>SourceIndex</name><dataType>ui4</dataType></stateVariable>
    <stateVariable sendEvents="yes"><name>SourceXml</name><dataType>string</dataType></stateVariable>
  </serviceStateTable>
</scpd>"#;

const SCPD_OH_PLAYLIST: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<scpd xmlns="urn:schemas-upnp-org:service-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <actionList>
    <action><name>Play</name></action>
    <action><name>Pause</name></action>
    <action><name>Stop</name></action>
    <action><name>Next</name></action>
    <action><name>Previous</name></action>
    <action><name>SetRepeat</name></action>
    <action><name>Repeat</name></action>
    <action><name>SetShuffle</name></action>
    <action><name>Shuffle</name></action>
    <action><name>SeekSecondAbsolute</name></action>
    <action><name>SeekId</name></action>
    <action><name>SeekIndex</name></action>
    <action><name>TransportState</name></action>
    <action><name>Id</name></action>
    <action><name>Read</name></action>
    <action><name>ReadList</name></action>
    <action><name>Insert</name></action>
    <action><name>DeleteId</name></action>
    <action><name>DeleteAll</name></action>
    <action><name>TracksMax</name></action>
    <action><name>IdArray</name></action>
    <action><name>ProtocolInfo</name></action>
  </actionList>
  <serviceStateTable>
    <stateVariable sendEvents="yes"><name>TransportState</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="yes"><name>Id</name><dataType>ui4</dataType></stateVariable>
    <stateVariable sendEvents="yes"><name>IdArray</name><dataType>bin.base64</dataType></stateVariable>
  </serviceStateTable>
</scpd>"#;

const SCPD_OH_TIME: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<scpd xmlns="urn:schemas-upnp-org:service-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <actionList><action><name>Time</name></action></actionList>
  <serviceStateTable>
    <stateVariable sendEvents="yes"><name>Duration</name><dataType>ui4</dataType></stateVariable>
    <stateVariable sendEvents="yes"><name>Seconds</name><dataType>ui4</dataType></stateVariable>
  </serviceStateTable>
</scpd>"#;

const SCPD_OH_INFO: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<scpd xmlns="urn:schemas-upnp-org:service-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <actionList>
    <action><name>Counters</name></action>
    <action><name>Track</name></action>
    <action><name>Details</name></action>
    <action><name>Metatext</name></action>
  </actionList>
  <serviceStateTable>
    <stateVariable sendEvents="yes"><name>Uri</name><dataType>string</dataType></stateVariable>
    <stateVariable sendEvents="yes"><name>Metadata</name><dataType>string</dataType></stateVariable>
  </serviceStateTable>
</scpd>"#;

const SCPD_OH_VOLUME: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<scpd xmlns="urn:schemas-upnp-org:service-1-0">
  <specVersion><major>1</major><minor>0</minor></specVersion>
  <actionList>
    <action><name>Characteristics</name></action>
    <action><name>SetVolume</name></action>
    <action><name>Volume</name></action>
    <action><name>VolumeInc</name></action>
    <action><name>VolumeDec</name></action>
    <action><name>SetMute</name></action>
    <action><name>Mute</name></action>
    <action><name>VolumeLimit</name></action>
    <action><name>Balance</name></action>
    <action><name>Fade</name></action>
  </actionList>
  <serviceStateTable>
    <stateVariable sendEvents="yes"><name>Volume</name><dataType>ui4</dataType></stateVariable>
    <stateVariable sendEvents="yes"><name>Mute</name><dataType>boolean</dataType></stateVariable>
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
        assert!(xml.contains("<dlna:X_DLNADOC>DMR-1.50</dlna:X_DLNADOC>"));
        assert!(xml.contains("<iconList>"));
        assert!(xml.contains("/app-icon.jpg"));
        assert!(xml.contains(DLNA_RX_UDN));
        let targets = ssdp_service_targets();
        assert!(targets.iter().any(|(nt, _)| *nt == "urn:schemas-upnp-org:service:ConnectionManager:1"));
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

        let (st4, _, act_xml) = ctrl.handle_http(
            "/dlna-rx/control/avtransport",
            Some("\"urn:schemas-upnp-org:service:AVTransport:1#GetCurrentTransportActions\""),
            "<s:Body><u:GetCurrentTransportActions><InstanceID>0</InstanceID></u:GetCurrentTransportActions></s:Body>",
        );
        assert_eq!(st4, 200);
        assert!(act_xml.contains("<Actions>Play,Pause,Stop,Seek</Actions>"));

        let (st5, _, gena_xml) =
            ctrl.handle_http("/dlna-rx/event/avtransport", Some("SUBSCRIBE"), "");
        assert_eq!(st5, 200);
        assert!(gena_xml.contains("e:propertyset"));
        assert!(gena_xml.contains("LastChange"));

        let (st6, _, unsub_body) =
            ctrl.handle_http("/dlna-rx/event/avtransport", Some("UNSUBSCRIBE"), "");
        assert_eq!(st6, 200);
        assert!(unsub_body.is_empty());
    }

    #[test]
    fn test_scpd_xml_integrity_and_subnet_matching() {
        for scpd in [
            SCPD_AV_TRANSPORT,
            SCPD_RENDERING_CONTROL,
            SCPD_CONNECTION_MANAGER,
        ] {
            let mut declared_vars: std::collections::HashSet<String> =
                std::collections::HashSet::new();
            let mut pos = 0;
            while let Some(idx) = scpd[pos..].find("<stateVariable ") {
                let start = pos + idx;
                if let Some(end_rel) = scpd[start..].find("</stateVariable>") {
                    let block = &scpd[start..start + end_rel];
                    if let Some(name) = extract_xml_tag_text(block, "name") {
                        declared_vars.insert(name);
                    }
                    pos = start + end_rel + 16;
                } else {
                    break;
                }
            }
            assert!(!declared_vars.is_empty());

            let mut rpos = 0;
            while let Some(idx) = scpd[rpos..].find("<relatedStateVariable>") {
                let start = rpos + idx + "<relatedStateVariable>".len();
                let end = scpd[start..].find("</relatedStateVariable>").unwrap();
                let var_name = &scpd[start..start + end];
                assert!(
                    declared_vars.contains(var_name),
                    "missing stateVariable '{}' in SCPD",
                    var_name
                );
                rpos = start + end;
            }
        }

        // Verify advertise_ips picks real LAN before Tailscale/CGNAT and subnet-matches remote M-SEARCH
        let ips = select_advertise_ipv4_interfaces();
        assert!(!ips.is_empty());
        if ips.iter().any(|ip| !crate::ssdp::is_cgnat_ipv4(*ip)) {
            assert!(!crate::ssdp::is_cgnat_ipv4(ips[0]));
        }
        let candidates = vec![
            Ipv4Addr::new(192, 168, 50, 83),
            Ipv4Addr::new(10, 0, 0, 5),
        ];
        assert_eq!(
            pick_matching_local_ip(&candidates, IpAddr::V4(Ipv4Addr::new(10, 0, 0, 42))),
            Ipv4Addr::new(10, 0, 0, 5)
        );
        assert_eq!(
            pick_matching_local_ip(&candidates, IpAddr::V4(Ipv4Addr::new(192, 168, 50, 226))),
            Ipv4Addr::new(192, 168, 50, 83)
        );

        let cdata_xml = "<DIDL-Lite><item><dc:title><![CDATA[Night & Day]]></dc:title><dc:creator /></item></DIDL-Lite>";
        let p2 = parse_didl_metadata(cdata_xml);
        assert_eq!(p2.title, "Night & Day");
        assert_eq!(p2.artist, "");
    }

    #[test]
    fn test_get_protocol_info_declares_hires_sink_formats() {
        let ctrl = DlnaReceiverController::new();
        ctrl.running.store(true, Ordering::SeqCst);
        let (st, _, body) = ctrl.handle_http(
            "/dlna-rx/control/connection",
            Some("\"urn:schemas-upnp-org:service:ConnectionManager:1#GetProtocolInfo\""),
            "<s:Body><u:GetProtocolInfo /></s:Body>",
        );
        assert_eq!(st, 200);
        for required in [
            "http-get:*:audio/L24:*",
            "http-get:*:audio/x-flac:*",
            "http-get:*:audio/dsf:*",
            "http-get:*:audio/x-dff:*",
            "http-get:*:audio/dff:*",
            "http-get:*:audio/alac:*",
            "http-get:*:audio/x-aiff:*",
            "http-get:*:audio/flac:*",
            "http-get:*:audio/L16:*",
            "http-get:*:*:*",
        ] {
            assert!(
                body.contains(required),
                "GetProtocolInfo Sink missing '{}': {}",
                required,
                body
            );
        }
    }

    #[test]
    fn test_openhome_playlist_insert_play_and_volume() {
        let ctrl = DlnaReceiverController::new();
        ctrl.running.store(true, Ordering::SeqCst);

        // Device XML advertises OpenHome services
        let (st_xml, _, xml_body) = ctrl.handle_http("/dlna-rx/device.xml", None, "");
        assert_eq!(st_xml, 200);
        assert!(xml_body.contains("urn:av-openhome-org:service:Product:1"));
        assert!(xml_body.contains("urn:av-openhome-org:service:Playlist:1"));

        // Insert track into OpenHome Playlist
        let insert_body = "<s:Body><u:Insert><AfterId>0</AfterId><Uri>http://192.168.1.10/track.flac</Uri><Metadata>&lt;DIDL-Lite&gt;&lt;item&gt;&lt;dc:title&gt;Blue in Green&lt;/dc:title&gt;&lt;dc:creator&gt;Miles Davis&lt;/dc:creator&gt;&lt;/item&gt;&lt;/DIDL-Lite&gt;</Metadata></u:Insert></s:Body>";
        let (st_ins, _, body_ins) = ctrl.handle_http(
            "/dlna-rx/control/oh-playlist",
            Some("\"urn:av-openhome-org:service:Playlist:1#Insert\""),
            insert_body,
        );
        assert_eq!(st_ins, 200);
        assert!(body_ins.contains("<NewId>1</NewId>"));

        // Play & verify status + Info::Track
        let (st_play, _, _) = ctrl.handle_http(
            "/dlna-rx/control/oh-playlist",
            Some("\"urn:av-openhome-org:service:Playlist:1#Play\""),
            "<s:Body><u:Play /></s:Body>",
        );
        assert_eq!(st_play, 200);
        let st = ctrl.status();
        assert_eq!(st.transport_state, "PLAYING");
        assert_eq!(st.title, "Blue in Green");
        assert_eq!(st.artist, "Miles Davis");

        // IdArray returns base64 of big-endian u32(1) = "AAAAAQ=="
        let (st_arr, _, body_arr) = ctrl.handle_http(
            "/dlna-rx/control/oh-playlist",
            Some("\"urn:av-openhome-org:service:Playlist:1#IdArray\""),
            "<s:Body><u:IdArray /></s:Body>",
        );
        assert_eq!(st_arr, 200);
        assert!(body_arr.contains("<Array>AAAAAQ==</Array>"));

        // Volume SetVolume + Volume
        let (st_vol, _, _) = ctrl.handle_http(
            "/dlna-rx/control/oh-volume",
            Some("\"urn:av-openhome-org:service:Volume:1#SetVolume\""),
            "<s:Body><u:SetVolume><Value>64</Value></u:SetVolume></s:Body>",
        );
        assert_eq!(st_vol, 200);
        assert_eq!(ctrl.status().volume, 64);
    }
}

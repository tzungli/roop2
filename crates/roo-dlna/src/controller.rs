use std::time::Duration;
use anyhow::{bail, Result};

pub fn format_hms_ms(seconds: f64) -> String {
    if seconds <= 0.0 || seconds.is_nan() {
        return String::new();
    }
    let s = seconds.floor() as u64;
    let hrs = s / 3600;
    let mins = (s % 3600) / 60;
    let secs = s % 60;
    let ms = ((seconds - seconds.floor()) * 1000.0).floor() as u64;
    format!("{}:{:02}:{:02}.{:03}", hrs, mins, secs, ms)
}

pub struct UpnpController {
    client: reqwest::Client,
}

impl Default for UpnpController {
    fn default() -> Self {
        Self::new()
    }
}

impl UpnpController {
    pub fn new() -> Self {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();
        Self { client }
    }

    pub(crate) fn build_didl_pair(
        stream_url: &str,
        title: &str,
        artist: &str,
        album: &str,
        cover_url: Option<&str>,
        dsd_hz: Option<u32>,
        pcm_hz: Option<u32>,
        pcm_bits: Option<u16>,
        duration_sec: Option<f64>,
    ) -> (String, String) {
        let title_esc = xml_escape(title);
        let artist_esc = xml_escape(artist);
        let album_esc = xml_escape(album);
        let stream_url_esc = xml_escape(stream_url);
        let url_lower = stream_url.to_ascii_lowercase();
        let path_lower = url_lower.split('?').next().unwrap_or(&url_lower);
        let bits = match pcm_bits {
            Some(16) => 16,
            Some(32) => 32,
            _ => 24,
        };

        let dur_attr = duration_sec
            .map(format_hms_ms)
            .filter(|s| !s.is_empty())
            .map(|s| format!(" duration=\"{}\"", s))
            .unwrap_or_default();

        let res_tags = if let Some(hz) = dsd_hz {
            if path_lower.ends_with(".dff") {
                format!(
                    "<res protocolInfo=\"http-get:*:audio/x-dff:DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000\" sampleFrequency=\"{}\" bitsPerSample=\"1\" nrAudioChannels=\"2\"{}>{}</res>\
                     <res protocolInfo=\"http-get:*:audio/dff:DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000\" sampleFrequency=\"{}\" bitsPerSample=\"1\" nrAudioChannels=\"2\"{}>{}</res>\
                     <res protocolInfo=\"http-get:*:audio/x-dsd:*\" sampleFrequency=\"{}\" bitsPerSample=\"1\" nrAudioChannels=\"2\"{}>{}</res>\
                     <res protocolInfo=\"http-get:*:audio/x-dff:*\"{}>{}</res>",
                    hz, dur_attr, stream_url_esc, hz, dur_attr, stream_url_esc, hz, dur_attr, stream_url_esc, dur_attr, stream_url_esc
                )
            } else {
                format!(
                    "<res protocolInfo=\"http-get:*:audio/x-dsf:DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000\" sampleFrequency=\"{}\" bitsPerSample=\"1\" nrAudioChannels=\"2\"{}>{}</res>\
                     <res protocolInfo=\"http-get:*:audio/dsf:DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000\" sampleFrequency=\"{}\" bitsPerSample=\"1\" nrAudioChannels=\"2\"{}>{}</res>\
                     <res protocolInfo=\"http-get:*:audio/x-dsd:*\" sampleFrequency=\"{}\" bitsPerSample=\"1\" nrAudioChannels=\"2\"{}>{}</res>\
                     <res protocolInfo=\"http-get:*:audio/x-dsf:*\"{}>{}</res>",
                    hz, dur_attr, stream_url_esc, hz, dur_attr, stream_url_esc, hz, dur_attr, stream_url_esc, dur_attr, stream_url_esc
                )
            }
        } else {
            let pcm_attr = match pcm_hz {
                Some(hz) if hz > 0 => format!(" sampleFrequency=\"{}\" bitsPerSample=\"{}\" nrAudioChannels=\"2\"", hz, bits),
                _ => format!(" bitsPerSample=\"{}\" nrAudioChannels=\"2\"", bits),
            };
            if path_lower.ends_with(".flac") {
                format!(
                    "<res protocolInfo=\"http-get:*:audio/flac:DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000\"{}{}>{}</res>\
                     <res protocolInfo=\"http-get:*:audio/x-flac:*\"{}{}>{}</res>",
                    pcm_attr, dur_attr, stream_url_esc, pcm_attr, dur_attr, stream_url_esc
                )
            } else {
                format!(
                    "<res protocolInfo=\"http-get:*:audio/wav:DLNA.ORG_OP=01;DLNA.ORG_CI=0;DLNA.ORG_FLAGS=01700000000000000000000000000000\"{}{}>{}</res>\
                     <res protocolInfo=\"http-get:*:audio/x-wav:*\"{}{}>{}</res>",
                    pcm_attr, dur_attr, stream_url_esc, pcm_attr, dur_attr, stream_url_esc
                )
            }
        };

        let mut cover_tags = String::new();
        if let Some(curl) = cover_url {
            if !curl.trim().is_empty() {
                let c_esc = xml_escape(curl.trim());
                cover_tags = format!(
                    "<upnp:albumArtURI dlna:profileID=\"JPEG_TN\">{}</upnp:albumArtURI>\
                     <upnp:albumArtURI dlna:profileID=\"JPEG_SM\">{}</upnp:albumArtURI>\
                     <upnp:albumArtURI dlna:profileID=\"JPEG_MED\">{}</upnp:albumArtURI>\
                     <upnp:albumArtURI dlna:profileID=\"JPEG_LRG\">{}</upnp:albumArtURI>\
                     <upnp:albumArtURI>{}</upnp:albumArtURI>\
                     <upnp:icon>{}</upnp:icon>",
                    c_esc, c_esc, c_esc, c_esc, c_esc, c_esc
                );
            }
        }

        let mut optional_meta = String::new();
        if !artist_esc.is_empty() {
            optional_meta.push_str(&format!("<upnp:artist role=\"Performer\">{}</upnp:artist>", artist_esc));
            optional_meta.push_str(&format!("<upnp:artist>{}</upnp:artist>", artist_esc));
        }
        if !album_esc.is_empty() {
            optional_meta.push_str(&format!("<upnp:album>{}</upnp:album>", album_esc));
            optional_meta.push_str(&format!("<upnp:albumArtist>{}</upnp:albumArtist>", album_esc));
        }
        optional_meta.push_str(&cover_tags);

        let didl_rich = format!(
            "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\" xmlns:dlna=\"urn:schemas-dlna-org:metadata-1-0/\">\
            <item id=\"1\" parentID=\"0\" restricted=\"1\">\
            <dc:title>{}</dc:title>\
            <dc:creator>{}</dc:creator>\
            {}\
            <upnp:class>object.item.audioItem.musicTrack</upnp:class>\
            {}\
            </item>\
            </DIDL-Lite>",
            title_esc, artist_esc, optional_meta, res_tags
        );

        let didl_basic = format!(
            "<DIDL-Lite xmlns=\"urn:schemas-upnp-org:metadata-1-0/DIDL-Lite/\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\" xmlns:upnp=\"urn:schemas-upnp-org:metadata-1-0/upnp/\">\
            <item id=\"1\" parentID=\"0\" restricted=\"1\">\
            <dc:title>{}</dc:title>\
            <dc:creator>{}</dc:creator>\
            <upnp:class>object.item.audioItem.musicTrack</upnp:class>\
            {}\
            </item>\
            </DIDL-Lite>",
            title_esc, artist_esc, res_tags
        );

        (didl_rich, didl_basic)
    }

    pub async fn set_av_transport_uri(
        &self,
        control_url: &str,
        service_type: &str,
        stream_url: &str,
        title: &str,
        artist: &str,
        album: &str,
        cover_url: Option<&str>,
        dsd_hz: Option<u32>,
        pcm_hz: Option<u32>,
        pcm_bits: Option<u16>,
        duration_sec: Option<f64>,
    ) -> Result<()> {
        let st = if service_type.trim().is_empty() {
            "urn:schemas-upnp-org:service:AVTransport:1"
        } else {
            service_type.trim()
        };

        let (didl_rich, didl_basic) = Self::build_didl_pair(
            stream_url, title, artist, album, cover_url, dsd_hz, pcm_hz, pcm_bits, duration_sec,
        );

        // Attempt 1: Standard Rich Metadata (Title, Artist, Album, Cover Art)
        match self.send_set_av_transport_uri(control_url, st, stream_url, &didl_rich).await {
            Ok(_) => return Ok(()),
            Err(e1) => {
                tracing::warn!("[DLNA] SetAVTransportURI with rich metadata failed: {}. Retrying with basic metadata...", e1);
            }
        }

        // Attempt 2: Basic Metadata (Title + Creator only - verified working on all devices)
        match self.send_set_av_transport_uri(control_url, st, stream_url, &didl_basic).await {
            Ok(_) => return Ok(()),
            Err(e2) => {
                tracing::warn!("[DLNA] SetAVTransportURI with basic metadata failed: {}. Retrying with empty metadata...", e2);
            }
        }

        // Attempt 3: Empty metadata (universal UPnP specification fallback)
        self.send_set_av_transport_uri(control_url, st, stream_url, "").await
    }

    /// Standard UPnP Gapless Playback: queue next track URI on renderer before current track ends.
    pub async fn set_next_av_transport_uri(
        &self,
        control_url: &str,
        service_type: &str,
        stream_url: &str,
        title: &str,
        artist: &str,
        album: &str,
        cover_url: Option<&str>,
        dsd_hz: Option<u32>,
        pcm_hz: Option<u32>,
        pcm_bits: Option<u16>,
        duration_sec: Option<f64>,
    ) -> Result<()> {
        let st = if service_type.trim().is_empty() {
            "urn:schemas-upnp-org:service:AVTransport:1"
        } else {
            service_type.trim()
        };

        let (didl_rich, didl_basic) = Self::build_didl_pair(
            stream_url, title, artist, album, cover_url, dsd_hz, pcm_hz, pcm_bits, duration_sec,
        );

        if self.send_set_next_av_transport_uri(control_url, st, stream_url, &didl_rich).await.is_ok() {
            return Ok(());
        }
        if self.send_set_next_av_transport_uri(control_url, st, stream_url, &didl_basic).await.is_ok() {
            return Ok(());
        }
        self.send_set_next_av_transport_uri(control_url, st, stream_url, "").await
    }

    async fn send_set_next_av_transport_uri(
        &self,
        control_url: &str,
        service_type: &str,
        stream_url: &str,
        didl_raw: &str,
    ) -> Result<()> {
        let didl_escaped = if didl_raw.is_empty() {
            String::new()
        } else {
            xml_escape(didl_raw)
        };
        let next_uri_escaped = xml_escape(stream_url);

        if service_type.to_ascii_lowercase().contains("av-openhome-org:service:playlist") {
            let insert_body = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
                <s:Body>\
                <u:Insert xmlns:u=\"{}\">\
                <AfterId>0</AfterId>\
                <Uri>{}</Uri>\
                <Metadata>{}</Metadata>\
                </u:Insert>\
                </s:Body>\
                </s:Envelope>",
                service_type, next_uri_escaped, didl_escaped
            );
            return self.soap_action(control_url, &format!("{}#Insert", service_type), &insert_body).await;
        }

        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
            <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
            <s:Body>\
            <u:SetNextAVTransportURI xmlns:u=\"{}\">\
            <InstanceID>0</InstanceID>\
            <NextURI>{}</NextURI>\
            <NextURIMetaData>{}</NextURIMetaData>\
            </u:SetNextAVTransportURI>\
            </s:Body>\
            </s:Envelope>",
            service_type, next_uri_escaped, didl_escaped
        );

        self.soap_action(control_url, &format!("{}#SetNextAVTransportURI", service_type), &body).await
    }

    async fn send_set_av_transport_uri(
        &self,
        control_url: &str,
        service_type: &str,
        stream_url: &str,
        didl_raw: &str,
    ) -> Result<()> {
        let didl_escaped = if didl_raw.is_empty() {
            String::new()
        } else {
            xml_escape(didl_raw)
        };
        let current_uri_escaped = xml_escape(stream_url);

        if service_type.to_ascii_lowercase().contains("av-openhome-org:service:playlist") {
            let del_body = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
                <s:Body><u:DeleteAll xmlns:u=\"{}\" /></s:Body></s:Envelope>",
                service_type
            );
            let _ = self.soap_action(control_url, &format!("{}#DeleteAll", service_type), &del_body).await;
            if stream_url.is_empty() {
                return Ok(());
            }
            let ins_body = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
                <s:Body>\
                <u:Insert xmlns:u=\"{}\">\
                <AfterId>0</AfterId>\
                <Uri>{}</Uri>\
                <Metadata>{}</Metadata>\
                </u:Insert>\
                </s:Body>\
                </s:Envelope>",
                service_type, current_uri_escaped, didl_escaped
            );
            self.soap_action(control_url, &format!("{}#Insert", service_type), &ins_body).await?;
            let seek_body = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
                <s:Body><u:SeekIndex xmlns:u=\"{}\"><Value>0</Value></u:SeekIndex></s:Body></s:Envelope>",
                service_type
            );
            let _ = self.soap_action(control_url, &format!("{}#SeekIndex", service_type), &seek_body).await;
            return Ok(());
        }

        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
            <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
            <s:Body>\
            <u:SetAVTransportURI xmlns:u=\"{}\">\
            <InstanceID>0</InstanceID>\
            <CurrentURI>{}</CurrentURI>\
            <CurrentURIMetaData>{}</CurrentURIMetaData>\
            </u:SetAVTransportURI>\
            </s:Body>\
            </s:Envelope>",
            service_type, current_uri_escaped, didl_escaped
        );

        self.soap_action(control_url, &format!("{}#SetAVTransportURI", service_type), &body).await
    }

    pub async fn play(&self, control_url: &str, service_type: &str) -> Result<()> {
        let st = if service_type.trim().is_empty() {
            "urn:schemas-upnp-org:service:AVTransport:1"
        } else {
            service_type.trim()
        };

        if st.to_ascii_lowercase().contains("av-openhome-org:service:playlist") {
            let body = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
                <s:Body><u:Play xmlns:u=\"{}\" /></s:Body></s:Envelope>",
                st
            );
            return self.soap_action(control_url, &format!("{}#Play", st), &body).await;
        }

        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
            <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
            <s:Body>\
            <u:Play xmlns:u=\"{}\">\
            <InstanceID>0</InstanceID>\
            <Speed>1</Speed>\
            </u:Play>\
            </s:Body>\
            </s:Envelope>",
            st
        );
        self.soap_action(control_url, &format!("{}#Play", st), &body).await
    }

    pub async fn pause(&self, control_url: &str, service_type: &str) -> Result<()> {
        let st = if service_type.trim().is_empty() {
            "urn:schemas-upnp-org:service:AVTransport:1"
        } else {
            service_type.trim()
        };

        if st.to_ascii_lowercase().contains("av-openhome-org:service:playlist") {
            let body = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
                <s:Body><u:Pause xmlns:u=\"{}\" /></s:Body></s:Envelope>",
                st
            );
            return self.soap_action(control_url, &format!("{}#Pause", st), &body).await;
        }

        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
            <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
            <s:Body>\
            <u:Pause xmlns:u=\"{}\">\
            <InstanceID>0</InstanceID>\
            </u:Pause>\
            </s:Body>\
            </s:Envelope>",
            st
        );
        self.soap_action(control_url, &format!("{}#Pause", st), &body).await
    }

    pub async fn stop(&self, control_url: &str, service_type: &str) -> Result<()> {
        let st = if service_type.trim().is_empty() {
            "urn:schemas-upnp-org:service:AVTransport:1"
        } else {
            service_type.trim()
        };

        if st.to_ascii_lowercase().contains("av-openhome-org:service:playlist") {
            let body = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
                <s:Body><u:Stop xmlns:u=\"{}\" /></s:Body></s:Envelope>",
                st
            );
            return self.soap_action(control_url, &format!("{}#Stop", st), &body).await;
        }

        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
            <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
            <s:Body>\
            <u:Stop xmlns:u=\"{}\">\
            <InstanceID>0</InstanceID>\
            </u:Stop>\
            </s:Body>\
            </s:Envelope>",
            st
        );
        self.soap_action(control_url, &format!("{}#Stop", st), &body).await
    }

    /// Clear the active AVTransport URI (`CurrentURI=""`) to force hardware renderers
    /// to tear down their media pipeline and immediately flush buffered audio.
    pub async fn clear_uri(&self, control_url: &str, service_type: &str) -> Result<()> {
        let st = if service_type.trim().is_empty() {
            "urn:schemas-upnp-org:service:AVTransport:1"
        } else {
            service_type.trim()
        };
        self.send_set_av_transport_uri(control_url, st, "", "").await
    }

    pub async fn seek(&self, control_url: &str, service_type: &str, seconds: f64) -> Result<()> {
        let st = if service_type.trim().is_empty() {
            "urn:schemas-upnp-org:service:AVTransport:1"
        } else {
            service_type.trim()
        };

        let s = seconds.max(0.0).round() as u64;
        if st.to_ascii_lowercase().contains("av-openhome-org:service:playlist") {
            let body = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
                <s:Body><u:SeekSecondAbsolute xmlns:u=\"{}\"><Value>{}</Value></u:SeekSecondAbsolute></s:Body></s:Envelope>",
                st, s
            );
            return self.soap_action(control_url, &format!("{}#SeekSecondAbsolute", st), &body).await;
        }
        let hh = s / 3600;
        let mm = (s % 3600) / 60;
        let ss = s % 60;
        let target = format!("{:02}:{:02}:{:02}", hh, mm, ss);

        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
            <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
            <s:Body>\
            <u:Seek xmlns:u=\"{}\">\
            <InstanceID>0</InstanceID>\
            <Unit>REL_TIME</Unit>\
            <Target>{}</Target>\
            </u:Seek>\
            </s:Body>\
            </s:Envelope>",
            st, target
        );
        self.soap_action(control_url, &format!("{}#Seek", st), &body).await
    }

    pub async fn set_volume(&self, control_url: &str, service_type: &str, volume: u32) -> Result<()> {
        let st = if service_type.trim().is_empty() {
            "urn:schemas-upnp-org:service:RenderingControl:1"
        } else {
            service_type.trim()
        };

        let vol = volume.clamp(0, 100);
        if st.to_ascii_lowercase().contains("av-openhome-org:service:volume") {
            let body = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
                <s:Body><u:SetVolume xmlns:u=\"{}\"><Value>{}</Value></u:SetVolume></s:Body></s:Envelope>",
                st, vol
            );
            return self.soap_action(control_url, &format!("{}#SetVolume", st), &body).await;
        }
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
            <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
            <s:Body>\
            <u:SetVolume xmlns:u=\"{}\">\
            <InstanceID>0</InstanceID>\
            <Channel>Master</Channel>\
            <DesiredVolume>{}</DesiredVolume>\
            </u:SetVolume>\
            </s:Body>\
            </s:Envelope>",
            st, vol
        );
        self.soap_action(control_url, &format!("{}#SetVolume", st), &body).await
    }

    pub async fn get_volume(&self, control_url: &str, service_type: &str) -> Result<u32> {
        if control_url.trim().is_empty() {
            bail!("RenderingControl URL unavailable");
        }
        let st = if service_type.trim().is_empty() {
            "urn:schemas-upnp-org:service:RenderingControl:1"
        } else {
            service_type.trim()
        };

        if st.to_ascii_lowercase().contains("av-openhome-org:service:volume") {
            let body = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
                <s:Body><u:Volume xmlns:u=\"{}\" /></s:Body></s:Envelope>",
                st
            );
            let resp = self
                .client
                .post(control_url)
                .header("SOAPAction", format!("\"{}#Volume\"", st))
                .header("Content-Type", "text/xml; charset=\"utf-8\"")
                .header("User-Agent", "rooPlayer/0.2.2 UPnP/1.0 DLNADOC/1.50")
                .body(body)
                .send()
                .await?;
            if !resp.status().is_success() {
                let status = resp.status();
                let err_txt = resp.text().await.unwrap_or_default();
                bail!("OpenHome Volume failed [{}]: {}", status, err_txt);
            }
            let txt = resp.text().await?;
            let raw_vol = extract_xml_value(&txt, "Value")
                .ok_or_else(|| anyhow::anyhow!("Missing Value in OpenHome Volume response"))?;
            let parsed: u32 = raw_vol
                .trim()
                .parse()
                .map_err(|e| anyhow::anyhow!("Invalid OpenHome Volume '{}': {}", raw_vol, e))?;
            return Ok(parsed.clamp(0, 100));
        }

        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
            <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
            <s:Body>\
            <u:GetVolume xmlns:u=\"{}\">\
            <InstanceID>0</InstanceID>\
            <Channel>Master</Channel>\
            </u:GetVolume>\
            </s:Body>\
            </s:Envelope>",
            st
        );

        let resp = self.client.post(control_url)
            .header("SOAPAction", format!("\"{}#GetVolume\"", st))
            .header("Content-Type", "text/xml; charset=\"utf-8\"")
            .header("User-Agent", "rooPlayer/0.2.2 UPnP/1.0 DLNADOC/1.50")
            .body(body)
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let err_txt = resp.text().await.unwrap_or_default();
            bail!("GetVolume failed [{}]: {}", status, err_txt);
        }

        let txt = resp.text().await?;
        let raw_vol = extract_xml_value(&txt, "CurrentVolume")
            .ok_or_else(|| anyhow::anyhow!("Missing CurrentVolume in response"))?;
        let parsed: u32 = raw_vol
            .trim()
            .parse()
            .map_err(|e| anyhow::anyhow!("Invalid CurrentVolume '{}': {}", raw_vol, e))?;
        Ok(parsed.clamp(0, 100))
    }

    pub async fn get_position_info(&self, control_url: &str, service_type: &str) -> Result<(f64, f64)> {
        let (pos, dur, _) = self.get_position_info_full(control_url, service_type).await?;
        Ok((pos, dur))
    }

    pub async fn get_position_info_full(&self, control_url: &str, service_type: &str) -> Result<(f64, f64, String)> {
        let st = if service_type.trim().is_empty() {
            "urn:schemas-upnp-org:service:AVTransport:1"
        } else {
            service_type.trim()
        };

        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
            <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
            <s:Body>\
            <u:GetPositionInfo xmlns:u=\"{}\">\
            <InstanceID>0</InstanceID>\
            </u:GetPositionInfo>\
            </s:Body>\
            </s:Envelope>",
            st
        );

        let resp = self.client.post(control_url)
            .header("SOAPAction", format!("\"{}#GetPositionInfo\"", st))
            .header("Content-Type", "text/xml; charset=\"utf-8\"")
            .header("User-Agent", "rooPlayer/0.2.1 UPnP/1.0 DLNADOC/1.50")
            .body(body)
            .send()
            .await?
            .text()
            .await?;

        let rel_time = extract_xml_value(&resp, "RelTime").unwrap_or_default();
        let track_dur = extract_xml_value(&resp, "TrackDuration").unwrap_or_default();
        let track_uri = extract_xml_value(&resp, "TrackURI").unwrap_or_default();

        let pos_sec = parse_duration_hhmmss(&rel_time);
        let dur_sec = parse_duration_hhmmss(&track_dur);

        Ok((pos_sec, dur_sec, track_uri))
    }

    pub async fn get_transport_info(&self, control_url: &str, service_type: &str) -> Result<String> {
        let st = if service_type.trim().is_empty() {
            "urn:schemas-upnp-org:service:AVTransport:1"
        } else {
            service_type.trim()
        };

        if st.to_ascii_lowercase().contains("av-openhome-org:service:playlist") {
            let body = format!(
                "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
                <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
                <s:Body><u:TransportState xmlns:u=\"{}\" /></s:Body></s:Envelope>",
                st
            );
            let resp = self
                .client
                .post(control_url)
                .header("SOAPAction", format!("\"{}#TransportState\"", st))
                .header("Content-Type", "text/xml; charset=\"utf-8\"")
                .header("User-Agent", "rooPlayer/0.1.0 UPnP/1.0 DLNADOC/1.50")
                .body(body)
                .send()
                .await?
                .text()
                .await?;
            let raw = extract_xml_value(&resp, "Value").unwrap_or_default();
            let mapped = match raw.trim() {
                "Playing" => "PLAYING",
                "Paused" => "PAUSED_PLAYBACK",
                "Buffering" => "TRANSITIONING",
                _ => "STOPPED",
            };
            return Ok(mapped.to_string());
        }

        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
            <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
            <s:Body>\
            <u:GetTransportInfo xmlns:u=\"{}\">\
            <InstanceID>0</InstanceID>\
            </u:GetTransportInfo>\
            </s:Body>\
            </s:Envelope>",
            st
        );

        let resp = self.client.post(control_url)
            .header("SOAPAction", format!("\"{}#GetTransportInfo\"", st))
            .header("Content-Type", "text/xml; charset=\"utf-8\"")
            .header("User-Agent", "rooPlayer/0.1.0 UPnP/1.0 DLNADOC/1.50")
            .body(body)
            .send()
            .await?
            .text()
            .await?;

        let state = extract_xml_value(&resp, "CurrentTransportState")
            .unwrap_or_else(|| "UNKNOWN".to_string());
        Ok(state)
    }

    /// Query `ConnectionManager:GetProtocolInfo` and return the raw `<Sink>` protocol list.
    pub async fn get_protocol_info(&self, control_url: &str, service_type: &str) -> Result<String> {
        let st = if service_type.trim().is_empty() {
            "urn:schemas-upnp-org:service:ConnectionManager:1"
        } else {
            service_type.trim()
        };
        let body = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
            <s:Envelope xmlns:s=\"http://schemas.xmlsoap.org/soap/envelope/\" s:encodingStyle=\"http://schemas.xmlsoap.org/soap/encoding/\">\
            <s:Body>\
            <u:GetProtocolInfo xmlns:u=\"{}\"/>\
            </s:Body>\
            </s:Envelope>",
            st
        );
        let resp = self
            .client
            .post(control_url)
            .timeout(Duration::from_secs(2))
            .header("SOAPAction", format!("\"{}#GetProtocolInfo\"", st))
            .header("Content-Type", "text/xml; charset=\"utf-8\"")
            .header("User-Agent", "rooPlayer/0.1.0 UPnP/1.0 DLNADOC/1.50")
            .body(body)
            .send()
            .await?;
        if !resp.status().is_success() {
            bail!("GetProtocolInfo HTTP {}", resp.status());
        }
        let text = resp.text().await?;
        Ok(extract_xml_value(&text, "Sink").unwrap_or_default())
    }

    async fn soap_action(&self, url: &str, action: &str, body: &str) -> Result<()> {
        let resp = self.client.post(url)
            .header("SOAPAction", format!("\"{}\"", action))
            .header("Content-Type", "text/xml; charset=\"utf-8\"")
            .header("User-Agent", "rooPlayer/0.1.0 UPnP/1.0 DLNADOC/1.50")
            .body(body.to_string())
            .send()
            .await?;

        if !resp.status().is_success() {
            let status = resp.status();
            let err_txt = resp.text().await.unwrap_or_default();
            bail!("SOAP action failed [{}]: {}", status, err_txt);
        }
        Ok(())
    }
}

pub fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

pub fn extract_xml_value(xml: &str, tag_name: &str) -> Option<String> {
    let lower_xml = xml.to_ascii_lowercase();
    let lower_tag = tag_name.to_ascii_lowercase();

    let mut search_pos = 0;
    while let Some(start_bracket) = lower_xml[search_pos..].find('<') {
        let abs_start = search_pos + start_bracket;
        let rest = &lower_xml[abs_start + 1..];
        if rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('!') {
            search_pos = abs_start + 1;
            continue;
        }

        let tag_open_end = match rest.find('>') {
            Some(idx) => abs_start + 1 + idx,
            None => break,
        };

        let tag_content = &lower_xml[abs_start + 1..tag_open_end];
        let tag_ident = tag_content.split_whitespace().next().unwrap_or("");
        let bare_ident = tag_ident.split(':').last().unwrap_or(tag_ident);

        if bare_ident == lower_tag {
            let after_open = tag_open_end + 1;
            if after_open >= xml.len() {
                return None;
            }

            let mut close_pos = None;
            let mut cur_close = after_open;
            while let Some(c_idx) = lower_xml[cur_close..].find("</") {
                let abs_c = cur_close + c_idx;
                let c_rest = &lower_xml[abs_c + 2..];
                if let Some(c_end) = c_rest.find('>') {
                    let c_ident = lower_xml[abs_c + 2..abs_c + 2 + c_end].trim();
                    let c_bare = c_ident.split(':').last().unwrap_or(c_ident);
                    if c_bare == lower_tag {
                        close_pos = Some(abs_c);
                        break;
                    }
                    cur_close = abs_c + 2 + c_end;
                } else {
                    break;
                }
            }

            if let Some(end_idx) = close_pos {
                return Some(xml[after_open..end_idx].trim().to_string());
            }
        }

        search_pos = abs_start + 1;
    }
    None
}

pub fn parse_duration_hhmmss(s: &str) -> f64 {
    let trimmed = s.trim();
    if trimmed.is_empty() {
        return 0.0;
    }
    let parts: Vec<&str> = trimmed.split(':').collect();
    if parts.len() == 3 {
        let h: f64 = parts[0].parse().unwrap_or(0.0);
        let m: f64 = parts[1].parse().unwrap_or(0.0);
        let sec: f64 = parts[2].parse().unwrap_or(0.0);
        (h * 3600.0 + m * 60.0 + sec).max(0.0)
    } else if parts.len() == 2 {
        let m: f64 = parts[0].parse().unwrap_or(0.0);
        let sec: f64 = parts[1].parse().unwrap_or(0.0);
        (m * 60.0 + sec).max(0.0)
    } else {
        trimmed.parse::<f64>().unwrap_or(0.0).max(0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_xml_escape() {
        assert_eq!(xml_escape("Rock & Roll <Live>"), "Rock &amp; Roll &lt;Live&gt;");
        assert_eq!(xml_escape("http://192.168.1.5:39840/sox?a=1&b=2"), "http://192.168.1.5:39840/sox?a=1&amp;b=2");
    }

    #[test]
    fn test_extract_xml_value() {
        let xml = "<s:Envelope><s:Body><u:GetPositionInfoResponse xmlns:u=\"urn:schemas-upnp-org:service:AVTransport:1\"><Track>1</Track><TrackDuration>00:04:15.5</TrackDuration><RelTime>00:01:23</RelTime></u:GetPositionInfoResponse></s:Body></s:Envelope>";
        assert_eq!(extract_xml_value(xml, "RelTime"), Some("00:01:23".to_string()));
        assert_eq!(extract_xml_value(xml, "TrackDuration"), Some("00:04:15.5".to_string()));
        assert_eq!(extract_xml_value(xml, "Track"), Some("1".to_string()));
        assert_eq!(extract_xml_value(xml, "NotFound"), None);

        let xml_prefixed = "<s:Envelope><s:Body><u:GetPositionInfoResponse><u:RelTime>00:02:45</u:RelTime></u:GetPositionInfoResponse></s:Body></s:Envelope>";
        assert_eq!(extract_xml_value(xml_prefixed, "RelTime"), Some("00:02:45".to_string()));
    }

    #[test]
    fn test_parse_duration() {
        assert_eq!(parse_duration_hhmmss("01:02:03"), 3723.0);
        assert_eq!(parse_duration_hhmmss("00:01:23.5"), 83.5);
        assert_eq!(parse_duration_hhmmss("03:45"), 225.0);
    }

    #[test]
    fn test_format_hms_ms() {
        assert_eq!(format_hms_ms(0.0), "");
        assert_eq!(format_hms_ms(-5.0), "");
        assert_eq!(format_hms_ms(225.5), "0:03:45.500");
        assert_eq!(format_hms_ms(3661.123), "1:01:01.123");
    }

    #[test]
    fn test_build_didl_pair_dynamic_bit_depth_dff_and_flac() {
        let (rich32, _) = UpnpController::build_didl_pair(
            "http://192.168.1.5:39840/stream/t1/audio.wav",
            "Track32",
            "Artist",
            "Album",
            None,
            None,
            Some(384000),
            Some(32),
            Some(120.0),
        );
        assert!(rich32.contains("sampleFrequency=\"384000\" bitsPerSample=\"32\""));
        assert!(rich32.contains("http-get:*:audio/wav:"));

        let (rich16, _) = UpnpController::build_didl_pair(
            "http://192.168.1.5:39840/stream/t2/track.flac",
            "TrackFlac",
            "Artist",
            "Album",
            None,
            None,
            Some(44100),
            Some(16),
            None,
        );
        assert!(rich16.contains("bitsPerSample=\"16\""));
        assert!(rich16.contains("http-get:*:audio/flac:"));

        let (rich_dff, _) = UpnpController::build_didl_pair(
            "http://192.168.1.5:39840/stream/t3/audio.dff",
            "TrackDff",
            "Artist",
            "Album",
            None,
            Some(2822400),
            None,
            None,
            None,
        );
        assert!(rich_dff.contains("http-get:*:audio/x-dff:"));
        assert!(rich_dff.contains("bitsPerSample=\"1\""));
    }
}

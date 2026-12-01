use std::fmt;

use crate::RESPONSE_SIZE_BYTES_MAX;
use crate::audio::G711Codec;
use crate::channel::Channel;
use crate::error::{Error, Kind};

const RESOURCE_SIZE_BYTES_MAX: usize = 4096;
const PTZ_ARG_MAX: u32 = 1000;

/// HTTP methods supported by Dahua CGI requests.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Method {
    /// Read a CGI resource or attach to an event stream.
    Get,
    /// Post binary talkback audio or command data.
    Post,
    /// Replace a resource when required by a device endpoint.
    Put,
    /// Delete a resource explicitly selected by the caller.
    Delete,
}

impl Method {
    /// Returns the uppercase HTTP method token.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Delete => "DELETE",
        }
    }
}

impl fmt::Display for Method {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Standard Dahua PTZ command codes used with `ptz.cgi`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum PtzCode {
    /// Pan/tilt upward.
    Up,
    /// Pan/tilt downward.
    Down,
    /// Pan left.
    Left,
    /// Pan right.
    Right,
    /// Pan left and tilt up simultaneously.
    LeftUp,
    /// Pan right and tilt up simultaneously.
    RightUp,
    /// Pan left and tilt down simultaneously.
    LeftDown,
    /// Pan right and tilt down simultaneously.
    RightDown,
    /// Zoom in (telephoto).
    ZoomTele,
    /// Zoom out (wide).
    ZoomWide,
    /// Focus near.
    FocusNear,
    /// Focus far.
    FocusFar,
    /// Open iris.
    IrisLarge,
    /// Close iris.
    IrisSmall,
    /// Move to a stored preset index.
    GotoPreset,
    /// Store the current position at a preset index.
    SetPreset,
    /// Clear a stored preset index.
    ClearPreset,
}

impl PtzCode {
    /// Returns the exact Dahua CGI `code=` query parameter value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Up => "Up",
            Self::Down => "Down",
            Self::Left => "Left",
            Self::Right => "Right",
            Self::LeftUp => "LeftUp",
            Self::RightUp => "RightUp",
            Self::LeftDown => "LeftDown",
            Self::RightDown => "RightDown",
            Self::ZoomTele => "ZoomTele",
            Self::ZoomWide => "ZoomWide",
            Self::FocusNear => "FocusNear",
            Self::FocusFar => "FocusFar",
            Self::IrisLarge => "IrisLarge",
            Self::IrisSmall => "IrisSmall",
            Self::GotoPreset => "GotoPreset",
            Self::SetPreset => "SetPreset",
            Self::ClearPreset => "ClearPreset",
        }
    }
}

impl fmt::Display for PtzCode {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.as_str())
    }
}

/// Validated, origin-relative Dahua `/cgi-bin/` HTTP request.
#[derive(Clone, Eq, PartialEq)]
pub struct Request {
    method: Method,
    resource: String,
    content_type: Option<String>,
    body: Vec<u8>,
}

impl Request {
    /// Builds a read-only GET request for a validated `/cgi-bin/` URI.
    ///
    /// # Errors
    /// Rejects non-`/cgi-bin/` paths, traversal, fragments, control characters, and oversized URIs.
    pub fn get(resource: impl AsRef<str>) -> Result<Self, Error> {
        let resource = resource.as_ref();
        validate_resource(resource)?;
        Ok(Self {
            method: Method::Get,
            resource: resource.to_owned(),
            content_type: None,
            body: Vec::new(),
        })
    }

    /// Builds a POST request with an optional media type and bounded body.
    ///
    /// # Errors
    /// Rejects invalid `/cgi-bin/` paths, header injection in `content_type`, and oversized bodies.
    pub fn post(
        resource: impl AsRef<str>,
        content_type: Option<&str>,
        body: impl AsRef<[u8]>,
    ) -> Result<Self, Error> {
        Self::with_method(Method::Post, resource, content_type, body)
    }

    /// Builds a request with an explicit HTTP method, optional media type, and bounded body.
    ///
    /// # Errors
    /// Rejects GET bodies, invalid `/cgi-bin/` paths, invalid `content_type`, and oversized bodies.
    pub fn with_method(
        method: Method,
        resource: impl AsRef<str>,
        content_type: Option<&str>,
        body: impl AsRef<[u8]>,
    ) -> Result<Self, Error> {
        let body = body.as_ref();
        if body.len() > RESPONSE_SIZE_BYTES_MAX {
            return Err(Error::new(Kind::ResponseTooLarge));
        }
        if method == Method::Get && !body.is_empty() {
            return Err(Error::new(Kind::InvalidInput));
        }
        let validated_type = content_type
            .map(|value| {
                if value.is_empty()
                    || value.len() > 256
                    || value.bytes().any(|byte| byte.is_ascii_control())
                {
                    return Err(Error::new(Kind::InvalidInput));
                }
                Ok(value.to_owned())
            })
            .transpose()?;
        let mut request = Self::get(resource)?;
        request.method = method;
        request.content_type = validated_type;
        request.body = body.to_vec();
        Ok(request)
    }

    /// Returns the HTTP method.
    pub const fn method(&self) -> Method {
        self.method
    }

    /// Returns the validated `/cgi-bin/` path and query string.
    pub fn resource(&self) -> &str {
        &self.resource
    }

    /// Returns the optional `Content-Type` header for this request.
    pub fn content_type(&self) -> Option<&str> {
        self.content_type.as_deref()
    }

    /// Returns the request payload bytes.
    pub fn body(&self) -> &[u8] {
        &self.body
    }

    /// Builds `GET /cgi-bin/magicBox.cgi?action=getSystemInfo`.
    pub fn get_system_info() -> Result<Self, Error> {
        Self::get("/cgi-bin/magicBox.cgi?action=getSystemInfo")
    }

    /// Builds `GET /cgi-bin/magicBox.cgi?action=getSoftwareVersion`.
    pub fn get_software_version() -> Result<Self, Error> {
        Self::get("/cgi-bin/magicBox.cgi?action=getSoftwareVersion")
    }

    /// Builds `GET /cgi-bin/configManager.cgi?action=getConfig&name=Encode`.
    pub fn get_encode_config() -> Result<Self, Error> {
        Self::get("/cgi-bin/configManager.cgi?action=getConfig&name=Encode")
    }

    /// Builds `GET /cgi-bin/encode.cgi?action=getConfigCaps` with an optional 0-based channel.
    pub fn get_encode_caps(channel: Option<Channel>) -> Result<Self, Error> {
        channel.map_or_else(
            || Self::get("/cgi-bin/encode.cgi?action=getConfigCaps"),
            |ch| {
                Self::get(format!(
                    "/cgi-bin/encode.cgi?action=getConfigCaps&channel={}",
                    ch.zero_based_index()
                ))
            },
        )
    }

    /// Builds `GET /cgi-bin/devAudioOutput.cgi?action=getCollect`.
    pub fn get_audio_output_collect() -> Result<Self, Error> {
        Self::get("/cgi-bin/devAudioOutput.cgi?action=getCollect")
    }

    /// Builds `GET /cgi-bin/configManager.cgi?action=getConfig&name=MotionDetect`.
    pub fn get_motion_detect() -> Result<Self, Error> {
        Self::get("/cgi-bin/configManager.cgi?action=getConfig&name=MotionDetect")
    }

    /// Builds `GET /cgi-bin/configManager.cgi?action=setConfig&MotionDetect[<0-based>].Enable=<bool>`.
    pub fn set_motion_detect_enable(channel: Channel, enabled: bool) -> Result<Self, Error> {
        Self::get(format!(
            "/cgi-bin/configManager.cgi?action=setConfig&MotionDetect[{}].Enable={enabled}",
            channel.zero_based_index()
        ))
    }

    /// Builds `GET /cgi-bin/configManager.cgi?action=getConfig&name=VideoColor`.
    pub fn get_video_color() -> Result<Self, Error> {
        Self::get("/cgi-bin/configManager.cgi?action=getConfig&name=VideoColor")
    }

    /// Builds `GET /cgi-bin/snapshot.cgi?channel=<1-based>`.
    pub fn snapshot(channel: Channel) -> Result<Self, Error> {
        Self::get(format!(
            "/cgi-bin/snapshot.cgi?channel={}",
            channel.one_based()
        ))
    }

    /// Builds `GET /cgi-bin/eventManager.cgi?action=attach&codes=[All]`.
    pub fn event_attach() -> Result<Self, Error> {
        Self::get("/cgi-bin/eventManager.cgi?action=attach&codes=[All]")
    }

    /// Builds `GET /cgi-bin/ptz.cgi?action=start` for a channel, command code, and bounded args.
    ///
    /// # Errors
    /// Rejects any argument exceeding 1000.
    pub fn ptz_start(
        channel: Channel,
        code: PtzCode,
        arg1: u32,
        arg2: u32,
        arg3: u32,
    ) -> Result<Self, Error> {
        if arg1 > PTZ_ARG_MAX || arg2 > PTZ_ARG_MAX || arg3 > PTZ_ARG_MAX {
            return Err(Error::new(Kind::InvalidInput));
        }
        Self::get(format!(
            "/cgi-bin/ptz.cgi?action=start&channel={}&code={}&arg1={arg1}&arg2={arg2}&arg3={arg3}",
            channel.one_based(),
            code.as_str()
        ))
    }

    /// Builds `GET /cgi-bin/ptz.cgi?action=stop` for a channel and command code.
    pub fn ptz_stop(channel: Channel, code: PtzCode) -> Result<Self, Error> {
        Self::get(format!(
            "/cgi-bin/ptz.cgi?action=stop&channel={}&code={}&arg1=0&arg2=0&arg3=0",
            channel.one_based(),
            code.as_str()
        ))
    }

    /// Builds `GET /cgi-bin/ptz.cgi?action=getPresets&channel=<1-based>`.
    pub fn ptz_get_presets(channel: Channel) -> Result<Self, Error> {
        Self::get(format!(
            "/cgi-bin/ptz.cgi?action=getPresets&channel={}",
            channel.one_based()
        ))
    }

    /// Builds a preset recall request using `ptz.cgi?action=start&code=GotoPreset`.
    ///
    /// # Errors
    /// Rejects preset ID zero or values above 1000.
    pub fn ptz_goto_preset(channel: Channel, preset_id: u32) -> Result<Self, Error> {
        if preset_id == 0 || preset_id > PTZ_ARG_MAX {
            return Err(Error::new(Kind::InvalidInput));
        }
        Self::ptz_start(channel, PtzCode::GotoPreset, 0, preset_id, 0)
    }

    /// Builds `GET /cgi-bin/magicBox.cgi?action=reboot`.
    pub fn reboot() -> Result<Self, Error> {
        Self::get("/cgi-bin/magicBox.cgi?action=reboot")
    }

    /// Builds `POST /cgi-bin/audio.cgi?action=postAudio&httptype=singlepart&channel=<1-based>`.
    ///
    /// # Errors
    /// Rejects unsupported sample rates outside standard 8/16/32/44.1/48 kHz values.
    pub fn post_audio(channel: Channel, codec: G711Codec, rate_hz: u32) -> Result<Self, Error> {
        if !matches!(rate_hz, 8_000 | 16_000 | 32_000 | 44_100 | 48_000) {
            return Err(Error::new(Kind::InvalidInput));
        }
        Self::post(
            format!(
                "/cgi-bin/audio.cgi?action=postAudio&httptype=singlepart&channel={}",
                channel.one_based()
            ),
            Some(codec.content_type()),
            [],
        )
    }

    /// Builds `GET /cgi-bin/accessControl.cgi?action=openDoor&channel=<1-based>`.
    pub fn vto_open_door(channel: Channel) -> Result<Self, Error> {
        Self::get(format!(
            "/cgi-bin/accessControl.cgi?action=openDoor&channel={}",
            channel.one_based()
        ))
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Request")
            .field("method", &self.method)
            .field("resource", &self.resource)
            .field("body_size_bytes", &self.body.len())
            .finish_non_exhaustive()
    }
}

fn validate_resource(resource: &str) -> Result<(), Error> {
    if resource.len() > RESOURCE_SIZE_BYTES_MAX {
        return Err(Error::new(Kind::ResponseTooLarge));
    }
    if !resource.starts_with("/cgi-bin/")
        || !resource.is_ascii()
        || resource
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte == b' ')
        || resource.contains(['#', '\\'])
    {
        return Err(Error::new(Kind::InvalidInput));
    }
    let path_part = resource.split('?').next().unwrap_or(resource);
    if path_part
        .split('/')
        .skip(1)
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err(Error::new(Kind::InvalidInput));
    }
    let parsed = url::Url::parse(&format!("http://dahua.invalid{resource}"))
        .map_err(|_| Error::new(Kind::InvalidInput))?;
    if parsed.path() != path_part
        || !parsed.path().starts_with("/cgi-bin/")
        || parsed.fragment().is_some()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(Error::new(Kind::InvalidInput));
    }
    Ok(())
}

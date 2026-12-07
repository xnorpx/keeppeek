use super::{CameraEntry, ControlCommandError, MotionDetection, ReolinkClient, ServerState, proto};

mod capabilities;
mod doorbell;
mod ptz;
pub(super) use capabilities::{DahuaReport, Report, ptz_capability};
pub(super) use doorbell::{
    handle_get_chime_settings, handle_get_doorbell_settings, handle_set_chime_settings,
    handle_set_doorbell_settings,
};
pub(super) use ptz::{Owner, close_session, handle_ptz, stop_for_privacy};

pub(super) enum VendorControl {
    Reolink,
    Hikvision(crate::isapi::Route),
    Dahua(crate::dahua::Route),
}

pub(super) fn vendor_control(camera: &CameraEntry) -> Option<VendorControl> {
    if camera.control.is_some() {
        return Some(VendorControl::Reolink);
    }
    if let Some(route) = hikvision_route(camera) {
        return Some(VendorControl::Hikvision(route));
    }
    dahua_route(camera).map(VendorControl::Dahua)
}

pub(super) fn available(camera: &CameraEntry) -> bool {
    vendor_control(camera).is_some()
}

pub(super) enum Movement {
    Hikvision(::isapi::Ptz),
    Dahua {
        code: ::dahua::PtzCode,
        arg1: u32,
        arg2: u32,
        arg3: u32,
    },
    Reolink(super::PtzOp, u32),
}

impl Movement {
    pub const fn dahua_code(&self) -> Option<::dahua::PtzCode> {
        match self {
            Self::Dahua { code, .. } => Some(*code),
            Self::Hikvision(_) | Self::Reolink(..) => None,
        }
    }

    pub fn send(self, camera: &CameraEntry) -> anyhow::Result<()> {
        self.send_with_previous_dahua_code(camera, None)
    }

    pub fn send_with_previous_dahua_code(
        self,
        camera: &CameraEntry,
        previous_dahua_code: Option<::dahua::PtzCode>,
    ) -> anyhow::Result<()> {
        match self {
            Self::Hikvision(velocity) => {
                let route = hikvision_route(camera)
                    .ok_or_else(|| anyhow::anyhow!("Hikvision control is unavailable"))?;
                let response = hikvision_client(camera, &route)?
                    .command(&velocity.continuous(route.channel)?)?;
                anyhow::ensure!(
                    !response.reboot_required(),
                    "camera did not confirm immediate PTZ operation"
                );
                Ok(())
            }
            Self::Dahua {
                code,
                arg1,
                arg2,
                arg3,
            } => {
                let route = dahua_route(camera)
                    .ok_or_else(|| anyhow::anyhow!("Dahua control is unavailable"))?;
                let mut client = dahua_client(camera, &route)?;
                if let Some(previous) = previous_dahua_code
                    && previous != code
                {
                    let _ = client.ptz_stop(route.channel, previous);
                }
                client.ptz_start(route.channel, code, arg1, arg2, arg3)?;
                Ok(())
            }
            Self::Reolink(operation, speed) => super::reolink_ptz(
                camera
                    .control
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("Reolink control is unavailable"))?,
                operation,
                speed,
            ),
        }
    }
}

pub(super) fn movement(
    camera: &CameraEntry,
    movement: &proto::PtzContinuous,
) -> Result<Movement, ControlCommandError> {
    match vendor_control(camera) {
        Some(VendorControl::Hikvision(_)) => hikvision_movement(camera, movement),
        Some(VendorControl::Dahua(_)) => dahua_movement(camera, movement),
        Some(VendorControl::Reolink) | None => {
            let (operation, speed) = super::ptz_continuous_operation(movement)?;
            Ok(Movement::Reolink(operation, speed))
        }
    }
}

fn validate_ptz_axes(movement: &proto::PtzContinuous) -> Result<(), ControlCommandError> {
    let axes = [movement.pan, movement.tilt, movement.zoom];
    if axes
        .iter()
        .any(|axis| !axis.is_finite() || !(-1.0..=1.0).contains(axis))
        || axes.iter().all(|axis| *axis == 0.0)
    {
        return Err(ControlCommandError::new(
            proto::ErrorCode::InvalidRequest,
            400,
            "PTZ axes must be finite, normalized, and not all zero",
        ));
    }
    Ok(())
}

fn hikvision_movement(
    camera: &CameraEntry,
    movement: &proto::PtzContinuous,
) -> Result<Movement, ControlCommandError> {
    validate_ptz_axes(movement)?;
    let capabilities = camera
        .hikvision
        .as_ref()
        .and_then(|report| report.ptz.as_ref())
        .ok_or_else(|| unsupported("camera PTZ capabilities are not verified"))?;
    let pan = axis_speed(movement.pan, capabilities.pan_range())?;
    let tilt = axis_speed(movement.tilt, capabilities.tilt_range())?;
    let zoom = axis_speed(movement.zoom, capabilities.zoom_range())?;
    let velocity = ::isapi::Ptz::new(pan, tilt, zoom).map_err(|_| {
        ControlCommandError::new(proto::ErrorCode::InvalidRequest, 400, "invalid PTZ speed")
    })?;
    Ok(Movement::Hikvision(velocity))
}

fn dahua_movement(
    camera: &CameraEntry,
    movement: &proto::PtzContinuous,
) -> Result<Movement, ControlCommandError> {
    validate_ptz_axes(movement)?;
    let capabilities = camera
        .dahua
        .as_ref()
        .and_then(|report| report.ptz.as_ref())
        .filter(|ptz| ptz.supported)
        .ok_or_else(|| unsupported("camera PTZ capabilities are not verified"))?;
    let has_pan_tilt = movement.pan != 0.0 || movement.tilt != 0.0;
    if has_pan_tilt && movement.zoom != 0.0 {
        return Err(unsupported(
            "simultaneous PTZ steering and zoom is unavailable",
        ));
    }
    if has_pan_tilt && !capabilities.supports_pan_tilt {
        return Err(unsupported("camera does not report pan/tilt support"));
    }
    if movement.zoom != 0.0 && !capabilities.supports_zoom {
        return Err(unsupported("camera does not report zoom support"));
    }
    let (code, arg1, arg2, arg3) = map_dahua_ptz(movement)?;
    Ok(Movement::Dahua {
        code,
        arg1,
        arg2,
        arg3,
    })
}

fn map_dahua_ptz(
    movement: &proto::PtzContinuous,
) -> Result<(::dahua::PtzCode, u32, u32, u32), ControlCommandError> {
    use std::cmp::Ordering::{Equal, Greater, Less};
    let pan_cmp = movement
        .pan
        .partial_cmp(&0.0)
        .ok_or_else(|| unsupported("invalid pan axis"))?;
    let tilt_cmp = movement
        .tilt
        .partial_cmp(&0.0)
        .ok_or_else(|| unsupported("invalid tilt axis"))?;
    let zoom_cmp = movement
        .zoom
        .partial_cmp(&0.0)
        .ok_or_else(|| unsupported("invalid zoom axis"))?;
    let pan = dahua_speed(movement.pan);
    let tilt = dahua_speed(movement.tilt);
    let zoom = dahua_speed(movement.zoom);
    let mapped = match (pan_cmp, tilt_cmp, zoom_cmp) {
        (Less, Greater, _) => (::dahua::PtzCode::LeftUp, tilt, pan, 0),
        (Less, Less, _) => (::dahua::PtzCode::LeftDown, tilt, pan, 0),
        (Greater, Greater, _) => (::dahua::PtzCode::RightUp, tilt, pan, 0),
        (Greater, Less, _) => (::dahua::PtzCode::RightDown, tilt, pan, 0),
        (Less, Equal, _) => (::dahua::PtzCode::Left, 0, pan, 0),
        (Greater, Equal, _) => (::dahua::PtzCode::Right, 0, pan, 0),
        (Equal, Greater, _) => (::dahua::PtzCode::Up, 0, tilt, 0),
        (Equal, Less, _) => (::dahua::PtzCode::Down, 0, tilt, 0),
        (_, _, Greater) => (::dahua::PtzCode::ZoomTele, 0, zoom, 0),
        (_, _, Less) => (::dahua::PtzCode::ZoomWide, 0, zoom, 0),
        _ => return Err(unsupported("PTZ movement must include a nonzero axis")),
    };
    Ok(mapped)
}

fn dahua_speed(axis: f32) -> u32 {
    let steps = (axis.abs() * 8.0).round();
    if steps <= 1.0 {
        1
    } else if steps >= 8.0 {
        8
    } else {
        steps as u32
    }
}

fn unsupported(message: &str) -> ControlCommandError {
    ControlCommandError::new(proto::ErrorCode::UnsupportedRequest, 501, message)
}

fn axis_speed(axis: f32, range: Option<[i8; 2]>) -> Result<i8, ControlCommandError> {
    if axis == 0.0 {
        return Ok(0);
    }
    let [min, max] =
        range.ok_or_else(|| unsupported("camera does not report support for this PTZ axis"))?;
    let limit = if axis < 0.0 {
        f32::from(min).abs()
    } else {
        f32::from(max)
    };
    if limit == 0.0 {
        return Err(unsupported(
            "camera does not report support for this PTZ direction",
        ));
    }
    Ok((axis.signum() * (axis.abs() * limit).round().max(1.0)) as i8)
}

#[cfg(test)]
pub(super) fn stop(camera: &CameraEntry) -> anyhow::Result<()> {
    stop_with_dahua_code(camera, None)
}

pub(super) fn stop_with_dahua_code(
    camera: &CameraEntry,
    dahua_code: Option<::dahua::PtzCode>,
) -> anyhow::Result<()> {
    match vendor_control(camera) {
        Some(VendorControl::Hikvision(_)) => {
            Movement::Hikvision(::isapi::Ptz::new(0, 0, 0)?).send(camera)
        }
        Some(VendorControl::Dahua(route)) => {
            let code = dahua_code.unwrap_or(::dahua::PtzCode::Up);
            dahua_client(camera, &route)?.ptz_stop(route.channel, code)?;
            Ok(())
        }
        Some(VendorControl::Reolink) | None => {
            Movement::Reolink(super::PtzOp::Stop, super::PTZ_STOP_SPEED).send(camera)
        }
    }
}

pub(super) fn presets(camera: &CameraEntry) -> Result<Vec<proto::PtzPreset>, ControlCommandError> {
    if !ptz_capability(camera).presets {
        return Err(unsupported("camera does not report preset support"));
    }
    match vendor_control(camera) {
        Some(VendorControl::Hikvision(route)) => {
            let result = (|| -> anyhow::Result<_> {
                let mut client = hikvision_client(camera, &route)?;
                Ok(client
                    .query(&::isapi::management::Preset::list(route.channel)?)?
                    .into_iter()
                    .map(|preset| proto::PtzPreset {
                        preset_id: preset.id(),
                        name: preset.name().to_owned(),
                    })
                    .collect())
            })();
            result.map_err(|_| {
                ControlCommandError::new(
                    proto::ErrorCode::Unavailable,
                    502,
                    "camera PTZ preset query failed",
                )
            })
        }
        Some(VendorControl::Dahua(route)) => {
            let result = (|| -> anyhow::Result<_> {
                let mut client = dahua_client(camera, &route)?;
                Ok(client
                    .ptz_presets(route.channel)?
                    .into_iter()
                    .map(|preset| proto::PtzPreset {
                        preset_id: preset.index,
                        name: preset.name,
                    })
                    .collect())
            })();
            result.map_err(|_| {
                ControlCommandError::new(
                    proto::ErrorCode::Unavailable,
                    502,
                    "camera PTZ preset query failed",
                )
            })
        }
        Some(VendorControl::Reolink) | None => {
            let control = camera.control.as_ref().ok_or_else(|| {
                ControlCommandError::new(
                    proto::ErrorCode::Unavailable,
                    409,
                    "camera PTZ transport is unavailable",
                )
            })?;
            super::reolink_ptz_presets(control)
                .map_err(|_| {
                    ControlCommandError::new(
                        proto::ErrorCode::Unavailable,
                        502,
                        "camera PTZ preset query failed",
                    )
                })?
                .into_iter()
                .map(super::proto_ptz_preset)
                .collect()
        }
    }
}

pub(super) fn goto_preset(camera: &CameraEntry, preset: u32) -> anyhow::Result<()> {
    anyhow::ensure!(
        ptz_capability(camera).presets,
        "camera does not report preset support"
    );
    match vendor_control(camera) {
        Some(VendorControl::Hikvision(route)) => {
            let response = hikvision_client(camera, &route)?
                .command(&::isapi::Ptz::goto_preset(route.channel, preset)?)?;
            anyhow::ensure!(
                !response.reboot_required(),
                "camera did not confirm immediate preset operation"
            );
            Ok(())
        }
        Some(VendorControl::Dahua(route)) => {
            dahua_client(camera, &route)?.ptz_goto_preset(route.channel, preset)?;
            Ok(())
        }
        Some(VendorControl::Reolink) | None => super::reolink_goto_preset(
            camera
                .control
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("Reolink control is unavailable"))?,
            preset,
        ),
    }
}

fn hikvision_route(camera: &CameraEntry) -> Option<crate::isapi::Route> {
    if camera.info.is_reolink {
        return None;
    }
    crate::isapi::Route::for_control(
        &camera.configuration,
        camera.info.ports.http,
        camera.info.manufacturer.as_deref(),
    )
}

pub(super) fn dahua_route(camera: &CameraEntry) -> Option<crate::dahua::Route> {
    if camera.info.is_reolink {
        return None;
    }
    crate::dahua::Route::for_control_with_model(
        &camera.configuration,
        camera.info.ports.http,
        camera.info.manufacturer.as_deref(),
        camera.info.model.as_deref(),
    )
    .or_else(|| {
        camera
            .runtime_camera
            .as_ref()
            .filter(|_| camera.configuration.manufacturer_override().is_none())
            .and_then(crate::dahua::Route::for_camera)
    })
}

fn hikvision_client(
    camera: &CameraEntry,
    route: &crate::isapi::Route,
) -> anyhow::Result<::isapi::blocking::Client> {
    Ok(::isapi::blocking::Client::new(
        &route.origin,
        ::isapi::Credentials::new(
            camera.configuration.username.clone(),
            camera.configuration.password.clone(),
        ),
    )?)
}

fn dahua_client(
    camera: &CameraEntry,
    route: &crate::dahua::Route,
) -> anyhow::Result<::dahua::blocking::Client> {
    Ok(::dahua::blocking::Client::new(
        &route.origin,
        ::dahua::Credentials::new(
            camera.configuration.username.clone(),
            camera.configuration.password.clone(),
        ),
    )?)
}

pub(super) const fn is_reolink_bcudp(camera: &CameraEntry) -> bool {
    camera.sleep_when_idle
        || (camera.info.is_reolink
            && matches!(
                camera.configuration.backend,
                crate::cameras::CameraBackend::ReoProto
            )
            && matches!(
                camera.configuration.transport,
                crate::cameras::CameraTransport::Udp
            ))
}

fn motion_enable_state(camera: &CameraEntry) -> anyhow::Result<Option<bool>> {
    match vendor_control(camera) {
        Some(VendorControl::Hikvision(route)) => Ok(Some(
            hikvision_client(camera, &route)?
                .query(&::isapi::management::Motion::query(route.channel)?)?
                .enabled(),
        )),
        Some(VendorControl::Dahua(route)) => Ok(dahua_client(camera, &route)?
            .motion_detect_config()?
            .channel(route.channel)
            .map(|channel| channel.enabled)),
        Some(VendorControl::Reolink) | None => {
            let control = camera
                .control
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("motion detection control is unavailable"))?;
            let mut client = ReolinkClient::new_with_http_port(control.ip, control.http_port);
            client.login(&control.username, &control.password)?;
            client.motion_enable_state(0)
        }
    }
}

fn motion_enabled(camera: &CameraEntry) -> anyhow::Result<bool> {
    motion_enable_state(camera)?
        .ok_or_else(|| anyhow::anyhow!("camera does not expose a boolean motion enable toggle"))
}

pub(super) fn status(camera: &CameraEntry) -> MotionDetection {
    if is_reolink_bcudp(camera) {
        return MotionDetection {
            supported: camera.info.capabilities.events,
            controllable: false,
            enabled: None,
            error: None,
        };
    }
    if !available(camera) {
        return MotionDetection {
            supported: camera.info.capabilities.events,
            controllable: false,
            enabled: None,
            error: None,
        };
    }
    match motion_enable_state(camera) {
        Ok(Some(enabled)) => MotionDetection {
            supported: true,
            controllable: true,
            enabled: Some(enabled),
            error: None,
        },
        Ok(None) => MotionDetection {
            supported: camera.info.capabilities.events,
            controllable: false,
            enabled: None,
            error: None,
        },
        Err(error) => {
            tracing::debug!(
                camera_id = %camera.info.id,
                %error,
                "camera motion detection status read failed",
            );
            MotionDetection {
                supported: camera.info.capabilities.events,
                controllable: false,
                enabled: None,
                error: Some("camera motion configuration could not be read".to_owned()),
            }
        }
    }
}

pub(super) fn set_motion(
    state: &ServerState,
    camera_id: &str,
    enabled: bool,
) -> Result<MotionDetection, ControlCommandError> {
    let camera = state.camera(camera_id).ok_or_else(|| {
        ControlCommandError::new(proto::ErrorCode::NotFound, 404, "camera not found")
    })?;
    if is_reolink_bcudp(&camera) || !available(&camera) {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            409,
            "motion detection control is unavailable for this camera",
        ));
    }
    update_motion(&camera, enabled).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            "camera motion update failed; its outcome may be unknown",
        )
    })?;
    let actual = motion_enabled(&camera).map_err(|_| {
        ControlCommandError::new(
            proto::ErrorCode::Unavailable,
            502,
            "camera motion verification failed",
        )
    })?;
    if actual != enabled {
        return Err(ControlCommandError::new(
            proto::ErrorCode::Rejected,
            502,
            format!("camera motion state was {actual} after requesting {enabled}"),
        ));
    }
    Ok(MotionDetection {
        supported: true,
        controllable: true,
        enabled: Some(actual),
        error: None,
    })
}

fn update_motion(camera: &CameraEntry, enabled: bool) -> anyhow::Result<()> {
    match vendor_control(camera) {
        Some(VendorControl::Hikvision(route)) => {
            let mut client = hikvision_client(camera, &route)?;
            let mut motion = client.query(&::isapi::management::Motion::query(route.channel)?)?;
            motion.set_enabled(enabled)?;
            let result = client.command(&motion.update(route.channel)?)?;
            anyhow::ensure!(
                !result.reboot_required(),
                "camera accepted motion change but requires a reboot"
            );
            Ok(())
        }
        Some(VendorControl::Dahua(route)) => {
            dahua_client(camera, &route)?.set_motion_detect_enable(route.channel, enabled)?;
            Ok(())
        }
        Some(VendorControl::Reolink) | None => {
            let control = camera
                .control
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("motion detection control is unavailable"))?;
            let mut client = ReolinkClient::new_with_http_port(control.ip, control.http_port);
            client.login(&control.username, &control.password)?;
            client.set_alarm(0, enabled)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::TcpListener;

    use super::*;
    use crate::cameras::CameraConfig;

    #[test]
    fn reolink_udp_battery_motion_status_skips_http_without_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();

        let config: CameraConfig = toml::from_str(&format!(
            "ip='127.0.0.1'\nbackend='reo-proto'\ntransport='udp'\nusername='admin'\npassword='secret'\nhttp_port={port}\n"
        ))
        .unwrap();
        let state = ServerState::empty();
        let mut camera = crate::server::camera_entry(&config, None);
        camera.info.capabilities.events = true;
        state.upsert_camera(camera.clone());

        let battery_status = status(&camera);
        assert!(battery_status.supported);
        assert!(!battery_status.controllable);
        assert_eq!(battery_status.enabled, None);
        assert_eq!(battery_status.error, None);

        camera.info.capabilities.events = false;
        let disabled_status = status(&camera);
        assert!(!disabled_status.supported);
        assert!(!disabled_status.controllable);

        let err = set_motion(&state, "127.0.0.1", false).unwrap_err();
        assert_eq!(err.code, proto::ErrorCode::Unavailable);

        assert!(
            matches!(listener.accept(), Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock),
            "UDP battery camera must not open HTTP connections during motion status or control"
        );
    }

    #[test]
    fn retina_udp_reolink_uses_http_cgi_instead_of_bcudp() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        listener.set_nonblocking(true).unwrap();

        let config: CameraConfig = toml::from_str(&format!(
            "ip='127.0.0.1'\nbackend='retina'\ntransport='udp'\nusername='admin'\npassword='secret'\nhttp_port={port}\n"
        ))
        .unwrap();
        let mut reolink_retina_udp = crate::server::camera_entry(&config, None);
        reolink_retina_udp.info.is_reolink = true;
        reolink_retina_udp.info.capabilities.events = true;
        reolink_retina_udp.control = Some(crate::server::CameraControl {
            ip: config.ip,
            username: config.username.clone(),
            password: config.password,
            http_port: Some(port),
        });
        assert!(!is_reolink_bcudp(&reolink_retina_udp));

        let tcp_config: CameraConfig = toml::from_str(
            "ip='192.0.2.2'\nbackend='retina'\ntransport='tcp'\nusername='admin'\npassword='secret'\n",
        )
        .unwrap();
        let mut sleep_idle = crate::server::camera_entry(&tcp_config, None);
        assert!(!is_reolink_bcudp(&sleep_idle));
        sleep_idle.sleep_when_idle = true;
        assert!(is_reolink_bcudp(&sleep_idle));

        let accept_thread = std::thread::spawn(move || {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::time::Instant::now() < deadline {
                if let Ok((stream, _)) = listener.accept() {
                    drop(stream);
                    return true;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            false
        });

        let retina_status = status(&reolink_retina_udp);
        assert!(
            retina_status.error.is_some(),
            "Retina UDP Reolink camera must attempt HTTP CGI rather than short-circuiting as BCUDP"
        );
        assert!(
            accept_thread.join().unwrap(),
            "Retina UDP Reolink camera must open an HTTP CGI connection instead of skipping HTTP as BCUDP"
        );
    }
}

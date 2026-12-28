use chrono::{NaiveDate, Utc};
use clap::{Parser, Subcommand};
use onvif::soap::{self, client::AuthType};
use schema::transport;
use tracing::{debug, warn};
use url::Url;

#[derive(Parser)]
#[command(name = "camera", about = "ONVIF camera control tool")]
struct Args {
    #[arg(global = true, long, requires = "password")]
    username: Option<String>,

    #[arg(global = true, long, requires = "username")]
    password: Option<String>,

    /// Base camera HTTP URI before appending `service_path`.
    #[arg(global = true, long)]
    uri: Option<Url>,

    /// Service path appended to `uri`.
    #[arg(global = true, long, default_value = "onvif/device_service")]
    service_path: String,

    /// Adjust authentication timestamps for clock skew between host and camera.
    #[arg(short = 't', long)]
    fix_time: bool,

    /// Authentication mode: `Any` (default), `Digest`, or `UsernameToken`.
    #[arg(short = 'a', long, default_value = "Any")]
    auth_type: String,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    GetSystemDateAndTime,
    GetServiceCapabilities,
    GetStreamUris,
    GetSnapshotUris,
    GetHostname,
    GetDeviceInformation,
    SetHostname { hostname: String },
    GetStatus,
    GetAll,
}

struct Clients {
    devicemgmt: soap::client::Client,
    event: Option<soap::client::Client>,
    media: Option<soap::client::Client>,
    ptz: Option<soap::client::Client>,
}

impl Clients {
    fn new(args: &Args) -> Result<Self, String> {
        let creds = match (args.username.as_ref(), args.password.as_ref()) {
            (Some(username), Some(password)) => Some(soap::client::Credentials {
                username: username.clone(),
                password: password.clone(),
            }),
            (None, None) => None,
            _ => return Err("username and password must be specified together".to_owned()),
        };
        let base_uri = args
            .uri
            .as_ref()
            .ok_or_else(|| "--uri must be specified.".to_owned())?;
        let devicemgmt_uri = base_uri
            .join(&args.service_path)
            .map_err(|err| err.to_string())?;
        let auth_type = match args.auth_type.to_ascii_lowercase().as_str() {
            "digest" => AuthType::Digest,
            "usernametoken" => AuthType::UsernameToken,
            _ => AuthType::Any,
        };
        let mut out = Self {
            devicemgmt: soap::client::ClientBuilder::new(&devicemgmt_uri)
                .credentials(creds.clone())
                .auth_type(auth_type.clone())
                .build(),
            event: None,
            media: None,
            ptz: None,
        };

        let time_gap = compute_time_gap(args.fix_time, &mut out.devicemgmt)?;
        let services = schema::devicemgmt::get_services(
            &out.devicemgmt,
            &schema::devicemgmt::GetServices {
                include_capability: false,
            },
        )?;
        for service in &services.service {
            let service_url = Url::parse(&service.x_addr).map_err(|e| e.to_string())?;
            if !service_url.as_str().starts_with(base_uri.as_str()) {
                return Err(format!(
                    "Service URI {service_url} is not within base URI {base_uri}"
                ));
            }
            let svc = Some(
                soap::client::ClientBuilder::new(&service_url)
                    .credentials(creds.clone())
                    .auth_type(auth_type.clone())
                    .fix_time_gap(time_gap)
                    .build(),
            );
            match service.namespace.as_str() {
                "http://www.onvif.org/ver10/device/wsdl" => {
                    if service_url != devicemgmt_uri {
                        return Err(format!(
                            "advertised device mgmt uri {service_url} not expected {devicemgmt_uri}"
                        ));
                    }
                }
                "http://www.onvif.org/ver10/events/wsdl" => out.event = svc,
                "http://www.onvif.org/ver10/media/wsdl" => out.media = svc,
                "http://www.onvif.org/ver20/ptz/wsdl" => out.ptz = svc,
                _ => debug!("ignoring service namespace {}", service.namespace),
            }
        }
        Ok(out)
    }
}

fn compute_time_gap(
    fix_time: bool,
    devicemgmt: &mut soap::client::Client,
) -> Result<Option<chrono::Duration>, String> {
    if !fix_time {
        return Ok(None);
    }
    let device_time =
        schema::devicemgmt::get_system_date_and_time(devicemgmt, &Default::default())?
            .system_date_and_time;
    let Some(utc_time) = &device_time.utc_date_time else {
        warn!("GetSystemDateAndTimeResponse omits UTCDateTime");
        return Ok(None);
    };
    let pc_time = Utc::now();
    let date = &utc_time.date;
    let t = &utc_time.time;
    let parsed = NaiveDate::from_ymd_opt(date.year, date.month as u32, date.day as u32)
        .and_then(|d| d.and_hms_opt(t.hour as u32, t.minute as u32, t.second as u32))
        .ok_or_else(|| "camera returned out-of-range UTCDateTime".to_owned())?
        .and_utc();
    let diff = parsed - pc_time;
    if diff.num_seconds().abs() > 60 {
        devicemgmt.set_fix_time_gap(Some(diff));
    }
    Ok(Some(diff))
}

fn get_device_information(clients: &Clients) -> Result<(), transport::Error> {
    let info =
        schema::devicemgmt::get_device_information(&clients.devicemgmt, &Default::default())?;
    println!("{info:#?}");
    Ok(())
}

fn get_service_capabilities(clients: &Clients) {
    if let Some(ref event) = clients.event {
        match schema::event::get_service_capabilities(event, &Default::default()) {
            Ok(capability) => println!("event: {capability:#?}"),
            Err(error) => println!("Failed to fetch event: {error}"),
        }
    }
}

fn get_system_date_and_time(clients: &Clients) {
    let date =
        schema::devicemgmt::get_system_date_and_time(&clients.devicemgmt, &Default::default());
    println!("{date:#?}");
}

fn get_stream_uris(clients: &Clients) -> Result<(), transport::Error> {
    let media_client = clients
        .media
        .as_ref()
        .ok_or_else(|| transport::Error::Other("Client media is not available".into()))?;
    let profiles = schema::media::get_profiles(media_client, &Default::default())?;
    for p in &profiles.profiles {
        let req = schema::media::GetStreamUri {
            profile_token: schema::onvif::ReferenceToken(p.token.0.clone()),
            stream_setup: schema::onvif::StreamSetup {
                stream: schema::onvif::StreamType::RtpUnicast,
                transport: schema::onvif::Transport {
                    protocol: schema::onvif::TransportProtocol::Rtsp,
                    tunnel: vec![],
                },
            },
        };
        let resp = schema::media::get_stream_uri(media_client, &req)?;
        println!("token={} name={}", p.token.0, p.name.0);
        println!("    {}", resp.media_uri.uri);
    }
    Ok(())
}

fn get_snapshot_uris(clients: &Clients) -> Result<(), transport::Error> {
    let media_client = clients
        .media
        .as_ref()
        .ok_or_else(|| transport::Error::Other("Client media is not available".into()))?;
    let profiles = schema::media::get_profiles(media_client, &Default::default())?;
    for p in &profiles.profiles {
        let req = schema::media::GetSnapshotUri {
            profile_token: schema::onvif::ReferenceToken(p.token.0.clone()),
        };
        let resp = schema::media::get_snapshot_uri(media_client, &req)?;
        println!("token={} name={}", p.token.0, p.name.0);
        println!("    snapshot_uri={}", resp.media_uri.uri);
    }
    Ok(())
}

fn get_hostname(clients: &Clients) -> Result<(), transport::Error> {
    let resp = schema::devicemgmt::get_hostname(&clients.devicemgmt, &Default::default())?;
    println!(
        "{}",
        resp.hostname_information
            .name
            .as_deref()
            .unwrap_or("(unset)")
    );
    Ok(())
}

fn set_hostname(clients: &Clients, hostname: String) -> Result<(), transport::Error> {
    schema::devicemgmt::set_hostname(
        &clients.devicemgmt,
        &schema::devicemgmt::SetHostname { name: hostname },
    )?;
    Ok(())
}

fn get_status(clients: &Clients) -> Result<(), transport::Error> {
    if let Some(ref ptz) = clients.ptz {
        let media_client = clients
            .media
            .as_ref()
            .ok_or_else(|| transport::Error::Other("Client media is not available".into()))?;
        let profiles = schema::media::get_profiles(media_client, &Default::default())?;
        if let Some(profile) = profiles.profiles.first() {
            let profile_token = schema::onvif::ReferenceToken(profile.token.0.clone());
            let status = schema::ptz::get_status(ptz, &schema::ptz::GetStatus { profile_token })?;
            println!("ptz status: {status:#?}");
        }
    }
    Ok(())
}

fn main() {
    tracing_subscriber::fmt::init();

    let args = Args::parse();
    let clients = Clients::new(&args).unwrap();

    match args.cmd {
        Cmd::GetSystemDateAndTime => get_system_date_and_time(&clients),
        Cmd::GetServiceCapabilities => get_service_capabilities(&clients),
        Cmd::GetStreamUris => get_stream_uris(&clients).unwrap(),
        Cmd::GetSnapshotUris => get_snapshot_uris(&clients).unwrap(),
        Cmd::GetHostname => get_hostname(&clients).unwrap(),
        Cmd::SetHostname { hostname } => set_hostname(&clients, hostname).unwrap(),
        Cmd::GetDeviceInformation => get_device_information(&clients).unwrap(),
        Cmd::GetStatus => get_status(&clients).unwrap(),
        Cmd::GetAll => {
            get_system_date_and_time(&clients);
            get_service_capabilities(&clients);
            let _ = get_device_information(&clients);
            let _ = get_stream_uris(&clients);
            let _ = get_snapshot_uris(&clients);
            let _ = get_hostname(&clients);
            let _ = get_status(&clients);
        }
    }
}

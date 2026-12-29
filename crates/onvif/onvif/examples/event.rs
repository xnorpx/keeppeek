use std::time::Duration;

use onvif::{
    event::{Client, Endpoint, Operation, Pull, Request, Subscription},
    soap::client::Credentials,
};

const POLL_ITERATIONS_MAX: usize = 64;

fn main() {
    let device_endpoint = Endpoint::new("http://192.168.1.50/onvif/device_service").unwrap();
    let creds = Credentials {
        username: "admin".to_owned(),
        password: "admin".to_owned(),
    };

    let mut client = Client::new(device_endpoint, creds).unwrap();
    let Some(service) = client.discover(Duration::from_secs(5)).unwrap() else {
        println!("Camera does not advertise an ONVIF event service");
        return;
    };

    let create_req = Request::create(service.endpoint(), Duration::from_secs(60)).unwrap();
    let create_bytes = client.execute(&create_req, Duration::from_secs(5)).unwrap();
    let subscription = Subscription::parse(service.endpoint(), &create_bytes).unwrap();

    for _ in 0..POLL_ITERATIONS_MAX {
        let pull_req = subscription
            .request(Operation::Pull {
                timeout: Duration::from_secs(2),
                limit: 32,
            })
            .unwrap();
        match client.execute(&pull_req, Duration::from_secs(5)) {
            Ok(bytes) => match Pull::parse(&bytes) {
                Ok(pull) if !pull.notifications.is_empty() => {
                    println!("Notification Message: {:?}", pull.notifications[0]);
                }
                Ok(_) => println!("No new notification message"),
                Err(err) => println!("Parse error: {err}"),
            },
            Err(err) => println!("Request error: {err}"),
        }
        std::thread::sleep(Duration::from_secs(1));
    }

    if let Ok(unsub) = subscription.request(Operation::Unsubscribe) {
        let _ = client.execute(&unsub, Duration::from_secs(5));
    }
}

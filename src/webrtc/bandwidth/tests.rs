use super::*;

mod cases;
mod codecs;
mod diagnostic_states;
mod diagnostics;
mod fixture;
mod handover;
mod lifecycle;
mod preopen;
mod trace;

use fixture::SharedFixture;

#[test]
fn shared_feedback_reaches_real_auto_subscriptions() {
    let mut fixture = SharedFixture::new(&[StreamQuality::Auto]);
    fixture.feedback(6_000_000, 0);

    let allocation = fixture.allocation(0);
    assert!(
        allocation > 0,
        "shared TWCC feedback never reached the Auto track"
    );
    assert!(
        allocation <= 6_000_000,
        "track allocation exceeds session feedback"
    );
    assert_eq!(fixture.active_stream(0), StreamKind::Sub);
}

#[test]
fn shared_feedback_is_a_session_budget_not_a_budget_per_track() {
    let mut fixture = SharedFixture::new(&[StreamQuality::Auto; 3]);
    fixture.feedback(6_000_000, 0);

    let allocations: Vec<_> = (0..3).map(|index| fixture.allocation(index)).collect();
    assert!(allocations.iter().all(|allocation| *allocation > 0));
    assert!(allocations.iter().sum::<u64>() <= 6_000_000);
    assert!(allocations.iter().all(|allocation| *allocation < 4_000_000));
    fixture.assert_subscriber_bounds();
}

#[test]
fn bursty_fixed_substreams_do_not_starve_focused_auto_upgrade() {
    let mut fixture = SharedFixture::new(&[StreamQuality::Auto; 5]);
    {
        let mut sources = fixture.session.inner.sources.lock().unwrap();
        let focused_main = fixture.media.tracks[0].runtime.subscription.high_source;
        let focused_state = sources.entry(focused_main).or_default();
        focused_state.bitrate.estimate_bps = Some(8_000_000);
        for index in 1..5 {
            let sub = fixture.media.tracks[index]
                .runtime
                .subscription
                .low_source
                .unwrap();
            let state = sources.entry(sub).or_default();
            state.bitrate.estimate_bps = Some(512_000);
            state.bitrate.max_frame_bytes = 300_000;
        }
    }
    for index in 1..5 {
        fixture.replace_quality(index, StreamQuality::Low);
    }
    fixture.prime();
    fixture.feedback(25_000_000, 100);
    fixture.advance(100, false);
    assert!(
        fixture.allocation(0) >= 15_000_000,
        "bursty background substreams over-reserved session budget: allocation={}",
        fixture.allocation(0)
    );
    fixture.advance(3_100, true);
    assert_eq!(fixture.active_stream(0), StreamKind::Main);
    fixture.close();
}

#[test]
fn eight_camera_overview_and_focused_auto_upgrade_probe_above_20_mbps() {
    assert_eq!(INITIAL_EGRESS_BITRATE, Bitrate::mbps(12));
    assert_eq!(MAX_DESIRED_BITRATE, Bitrate::mbps(100));

    let mut fixture = SharedFixture::new(&[StreamQuality::Auto; 8]);
    let seed_rates = |fixture: &SharedFixture| {
        let mut sources = fixture.session.inner.sources.lock().unwrap();
        let focused_main = fixture.media.tracks[0].runtime.subscription.high_source;
        sources
            .entry(focused_main)
            .or_default()
            .bitrate
            .estimate_bps = Some(8_000_000);
        for index in 1..8 {
            let sub = fixture.media.tracks[index]
                .runtime
                .subscription
                .low_source
                .unwrap();
            sources.entry(sub).or_default().bitrate.estimate_bps = Some(1_200_000);
        }
    };
    seed_rates(&fixture);
    for index in 1..8 {
        fixture.replace_quality(index, StreamQuality::Low);
    }
    fixture.prime();

    // While focused track 0 is on Sub in Auto mode:
    // - 7 Low substreams desire 7 * 1.5 Mbps = 10.5 Mbps (reserving 7 * 1.2 Mbps = 8.4 Mbps)
    // - 1 Auto Main desires 10 Mbps + 25% probe headroom = 12.5 Mbps
    // Total desired = 23 Mbps (no longer capped at 20 Mbps).
    let before_upgrade_desired = fixture.media.bandwidth.desired_bitrate_bps.unwrap();
    assert_eq!(before_upgrade_desired, 23_000_000);

    fixture.feedback(25_000_000, 100);
    fixture.advance(100, false);
    seed_rates(&fixture);
    fixture.advance(3_100, true);
    assert_eq!(fixture.active_stream(0), StreamKind::Main);

    seed_rates(&fixture);
    fixture.feedback(25_000_000, 3_200);
    // Once upgraded to Main, probe headroom drops and desired settles to 10.5 Mbps + 10 Mbps.
    assert_eq!(
        fixture.media.bandwidth.desired_bitrate_bps,
        Some(20_500_000)
    );
    fixture.close();
}

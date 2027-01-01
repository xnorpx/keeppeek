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
        focused_state.bitrate.set_estimate_bps(Some(8_000_000));
        for track in &fixture.media.tracks[1..5] {
            let sub = track.runtime.subscription.low_source.unwrap();
            let state = sources.entry(sub).or_default();
            state.bitrate.set_estimate_bps(Some(512_000));
            state.bitrate.set_max_frame_bytes(300_000);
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
    fixture.advance(1_100, true);
    assert_eq!(fixture.active_stream(0), StreamKind::Main);
    fixture.close();
}

#[test]
fn eight_camera_overview_and_focused_auto_upgrade_probe_above_20_mbps() {
    assert_eq!(INITIAL_EGRESS_BITRATE, Bitrate::mbps(12));
    assert_eq!(MAX_DESIRED_BITRATE, Bitrate::mbps(100));
    assert!(MAX_PROBE_PADDING_BITRATE.as_u64() <= MAX_DESIRED_BITRATE.as_u64());

    let mut fixture = SharedFixture::new(&[StreamQuality::Auto; 8]);
    let seed_rates = |fixture: &SharedFixture| {
        let mut sources = fixture.session.inner.sources.lock().unwrap();
        let focused_main = fixture.media.tracks[0].runtime.subscription.high_source;
        sources
            .entry(focused_main)
            .or_default()
            .bitrate
            .set_estimate_bps(Some(8_000_000));
        for track in &fixture.media.tracks[1..8] {
            let sub = track.runtime.subscription.low_source.unwrap();
            sources
                .entry(sub)
                .or_default()
                .bitrate
                .set_estimate_bps(Some(1_200_000));
        }
    };
    seed_rates(&fixture);
    for index in 1..8 {
        fixture.replace_quality(index, StreamQuality::Low);
    }
    fixture.prime();

    // While focused track 0 is on Sub in Auto mode:
    // - 7 Low substreams desire 7 * 1.5 Mbps = 10.5 Mbps (reserving 7 * 1.2 Mbps = 8.4 Mbps)
    // - 1 Auto Main desires 10 Mbps + 50% probe headroom = 15 Mbps
    // Total desired = 25.5 Mbps and padding floor = 8.4 Mbps + 10 Mbps = 18.4 Mbps.
    let before_upgrade_desired = fixture.media.bandwidth.desired_bitrate_bps.unwrap();
    assert_eq!(before_upgrade_desired, 25_500_000);
    assert_eq!(
        fixture.media.bandwidth.minimum_bitrate_bps,
        Some(18_400_000)
    );

    fixture.feedback(25_000_000, 100);
    fixture.advance(100, false);
    seed_rates(&fixture);
    fixture.advance(1_100, true);
    assert_eq!(fixture.active_stream(0), StreamKind::Main);

    seed_rates(&fixture);
    fixture.feedback(25_000_000, 1_200);
    // Once upgraded to Main, probe headroom and padding floor drop to 20.5 Mbps / 0 bps.
    assert_eq!(
        fixture.media.bandwidth.desired_bitrate_bps,
        Some(20_500_000)
    );
    assert_eq!(fixture.media.bandwidth.minimum_bitrate_bps, Some(0));
    fixture.close();
}

#[test]
fn probe_padding_minimum_is_capped_and_cleared_for_fixed_tracks() {
    let mut fixture = SharedFixture::new(&[StreamQuality::Auto; 4]);
    {
        let mut sources = fixture.session.inner.sources.lock().unwrap();
        for track in &fixture.media.tracks {
            let main = track.runtime.subscription.high_source;
            sources
                .entry(main)
                .or_default()
                .bitrate
                .set_estimate_bps(Some(8_000_000));
        }
    }
    fixture.prime();
    assert_eq!(
        fixture.media.bandwidth.minimum_bitrate_bps,
        Some(MAX_PROBE_PADDING_BITRATE.as_u64())
    );

    for index in 0..4 {
        fixture.replace_quality(index, StreamQuality::Low);
    }
    fixture.feedback(20_000_000, 100);
    assert_eq!(fixture.media.bandwidth.minimum_bitrate_bps, Some(0));
    fixture.close();
}

#[test]
fn keyframe_only_reserves_reduced_bandwidth_in_shared_session() {
    let mut fixture = SharedFixture::new(&[StreamQuality::Auto; 8]);
    {
        let mut sources = fixture.session.inner.sources.lock().unwrap();
        let focused_main = fixture.media.tracks[0].runtime.subscription.high_source;
        sources
            .entry(focused_main)
            .or_default()
            .bitrate
            .set_estimate_bps(Some(8_000_000));
        for track in &fixture.media.tracks[1..8] {
            let sub = track.runtime.subscription.low_source.unwrap();
            sources
                .entry(sub)
                .or_default()
                .bitrate
                .set_estimate_bps(Some(1_000_000));
        }
    }
    for index in 1..8 {
        fixture.replace_quality(index, StreamQuality::KeyframeOnly);
    }
    fixture.advance(1, true);
    fixture.advance(1_050, true);
    fixture.feedback(14_000_000, 1_100);
    // 7 KeyframeOnly substreams at 1 Mbps reserve 7 * 200 kbps = 1.4 Mbps instead of 7 Mbps.
    assert!(
        fixture.allocation(0) >= 12_000_000,
        "keyframe_only previews over-reserved bandwidth: allocation={}",
        fixture.allocation(0)
    );
    fixture.advance(1_100, false);
    fixture.advance(4_100, true);
    assert_eq!(fixture.active_stream(0), StreamKind::Main);
    fixture.close();
}

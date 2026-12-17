//! Minimal check: does str0m's accept_offer echo the remote mids in the answer?
use std::time::Instant;
use str0m::media::{Direction, MediaKind};

#[test]
fn answer_echoes_offer_mids() {
    str0m::crypto::from_feature_flags().install_process_default();
    let mut a = str0m::Rtc::builder().set_rtp_mode(true).build(Instant::now());
    let mut change = a.sdp_api();
    change.add_media(MediaKind::Audio, Direction::SendRecv, None, None, None);
    change.add_channel("oai-events".to_string());
    let (offer, _pending) = change.apply().unwrap();
    let offer_sdp = offer.to_sdp_string();

    let offer_mids: Vec<String> = offer_sdp
        .lines()
        .filter_map(|l| l.strip_prefix("a=mid:"))
        .map(|s| s.to_string())
        .collect();

    let mut b = str0m::Rtc::builder().set_rtp_mode(true).build(Instant::now());
    let offer2 = str0m::change::SdpOffer::from_sdp_string(&offer_sdp).unwrap();
    let answer = b.sdp_api().accept_offer(offer2).unwrap();
    let answer_sdp = answer.to_sdp_string();
    let answer_mids: Vec<String> = answer_sdp
        .lines()
        .filter_map(|l| l.strip_prefix("a=mid:"))
        .map(|s| s.to_string())
        .collect();

    eprintln!("offer mids:  {offer_mids:?}");
    eprintln!("answer mids: {answer_mids:?}");
    assert_eq!(offer_mids, answer_mids, "answer should echo offer mids");
}

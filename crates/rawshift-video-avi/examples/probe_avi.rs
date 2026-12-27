//! Print what the AVI demuxer sees in a file.
//!
//! `cargo run -p rawshift-video-avi --example probe_avi -- FILE [--packets]`

use std::fs::File;

use rawshift_video_avi::AviDemuxer;
use rawshift_video_core::Demuxer;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args().skip(1);
    let path = args.next().ok_or("usage: probe_avi FILE [--packets]")?;
    let list_packets = args.next().is_some_and(|arg| arg == "--packets");
    let mut demuxer = AviDemuxer::open(File::open(&path)?)?;

    println!("{:#?}", demuxer.metadata().container);
    for entry in &demuxer.metadata().common.extra {
        println!("{}: {:?}", entry.key.tag, entry.value);
    }
    for track in demuxer.tracks() {
        println!("{track:?}");
    }

    let (mut packets, mut keyframes) = (0, 0);
    while let Some(packet) = demuxer.next_packet()? {
        packets += 1;
        keyframes += u32::from(packet.is_keyframe);
        if list_packets {
            println!(
                "{} pts={:?} dts={:?} duration={:?} size={} key={}",
                packet.track,
                packet.pts,
                packet.dts,
                packet.duration,
                packet.data.len(),
                packet.is_keyframe,
            );
        }
    }
    println!("packets: {packets} ({keyframes} random access points)");
    Ok(())
}

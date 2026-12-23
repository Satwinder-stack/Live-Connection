//! Lists the Media Foundation H.264 encoders on this PC and whether each one works.
//!
//! cargo run -p opendesk-codec --example list_encoders

fn main() {
    for p in opendesk_codec::probe_media_foundation_encoders(1280, 720) {
        let kind = if p.hardware { "hardware" } else { "software" };
        match p.result {
            Ok(info) => println!("OK    {kind:8} {}: {info}", p.name),
            Err(why) => println!("FAIL  {kind:8} {}: {why}", p.name),
        }
    }
    let enc = opendesk_codec::H264Encoder::new(1280, 720, 30, 4_000_000).expect("an encoder");
    println!(
        "H264Encoder::new picks: {} (hardware: {})",
        enc.backend(),
        enc.is_hardware()
    );
}

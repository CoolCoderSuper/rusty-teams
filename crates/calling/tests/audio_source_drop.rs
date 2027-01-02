use std::pin::pin;
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use libwebrtc::audio_frame::AudioFrame;
use libwebrtc::audio_source::AudioSourceOptions;
use libwebrtc::audio_source::native::NativeAudioSource;

const SAMPLE_RATE: u32 = 48_000;
/// Large, so that a source is often dropped while WebRTC empties its queue.
const QUEUE_MS: u32 = 10_000;
const ROUNDS: u64 = 300;

#[test]
fn a_source_with_a_queue_can_be_dropped_at_any_time() {
    let samples = vec![0i16; (SAMPLE_RATE * QUEUE_MS / 1000) as usize];
    let frame = AudioFrame {
        data: samples.as_slice().into(),
        sample_rate: SAMPLE_RATE,
        num_channels: 1,
        samples_per_channel: samples.len() as u32,
    };
    for round in 0..ROUNDS {
        let options = AudioSourceOptions::default();
        let source = NativeAudioSource::new(options, SAMPLE_RATE, 1, QUEUE_MS);
        let mut context = Context::from_waker(Waker::noop());
        let captured = pin!(source.capture_frame(&frame)).poll(&mut context);
        assert!(matches!(captured, Poll::Ready(Ok(()))), "round {round}");
        std::thread::sleep(Duration::from_micros(round * 37 % 10_000));
        drop(source);
    }
}

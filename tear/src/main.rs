//! simee's Tear models, served to `tear test tear/Cargo.toml` (tear/README.md).
//!
//! Each model drives real simee code (or, where the code sits in a binary crate, the exact lock
//! discipline the cited lines use) through seeded sequences of actions and checks one or two named
//! invariants at quiet.

mod aap_frames;
mod adb_wire;
mod android_park;
mod arm64_stub;
mod audio_ring;
mod audio_tee;
mod avcc_stream;
mod breakpoint;
mod bundle;
mod clock_gate;
mod device_queue;
mod ext4_image;
mod farm;
mod flock;
mod guest_time;
mod h4;
mod hpack;
mod hub;
mod image_caches;
mod journal;
mod kvm_slots;
mod lease;
mod lease_conns;
mod log_ring;
mod loss;
mod mcp_tasks;
mod native_libs;
mod native_threads;
mod perf_store;
mod pool_plan;
mod recording_feed;
mod recording_holds;
mod recording_ring;
mod redir;
mod restart_budget;
mod sdk_channel;
mod signpost;
mod sparse;
mod state_lock;
mod transcode;
mod vcpu_stop;
mod vhal;
mod virtio_pci;
mod ws;
mod x86_apic_timer;
mod x86_clocks;
mod x86_ioapic;
mod x86_ioapic_refused;
mod x86_shootdown;
mod x86_timers;
mod x86cache;
mod x86serialize;
mod x86smp;

fn main() {
    let mut tests: Vec<Box<dyn tear_host::ErasedTest>> = vec![
        Box::new(flock::InstanceLockTest),
        Box::new(state_lock::StateLockTest),
        Box::new(redir::RedirTest),
        Box::new(signpost::SignpostTest),
        Box::new(transcode::TranscodeTest),
        Box::new(sdk_channel::SdkChannelTest),
        Box::new(clock_gate::ClockGateTest),
        Box::new(audio_tee::AudioTeeTest),
        Box::new(android_park::AndroidParkTest),
        Box::new(lease::LeaseTest),
        Box::new(lease_conns::LeaseConnsTest),
        Box::new(audio_ring::AudioRingTest),
        Box::new(virtio_pci::VirtioPciTest),
        Box::new(x86_timers::X86TimersTest),
        Box::new(x86_apic_timer::X86ApicTimerTest),
        Box::new(x86_ioapic::X86IoapicTest),
        Box::new(x86_ioapic_refused::X86IoapicRefusedTest),
        Box::new(x86_clocks::X86ClocksTest),
        Box::new(kvm_slots::KvmSlotsTest),
        Box::new(vcpu_stop::VcpuStopTest),
        Box::new(x86cache::BlocksTest(x86cache::Mix::Links)),
        Box::new(x86cache::BlocksTest(x86cache::Mix::First)),
        Box::new(x86cache::BlocksTest(x86cache::Mix::Beside)),
        Box::new(x86cache::BlocksTest(x86cache::Mix::Copies)),
        Box::new(x86cache::reads::ReadsTest(x86cache::reads::Focus::Retire)),
        Box::new(x86cache::reads::ReadsTest(x86cache::reads::Focus::Marks)),
        Box::new(x86cache::reads::ReadsTest(x86cache::reads::Focus::TagInside)),
        Box::new(x86cache::reads::ReadsTest(x86cache::reads::Focus::HostOffset)),
        Box::new(x86cache::GraceTest),
        Box::new(x86smp::SmpTest),
        Box::new(x86_shootdown::X86ShootdownTest),
        Box::new(journal::JournalTest),
        Box::new(adb_wire::AdbWireTest),
        Box::new(aap_frames::AapFramesTest),
        Box::new(h4::H4Test),
        Box::new(vhal::VhalTest),
        Box::new(hpack::HpackTest),
        Box::new(device_queue::DeviceQueueTest),
        Box::new(mcp_tasks::TasksTest),
        Box::new(guest_time::GuestTimeTest),
        Box::new(hub::HubTest),
        Box::new(recording_ring::RecordingRingTest),
        Box::new(recording_feed::RecordingFeedTest),
        Box::new(recording_holds::RecordingHoldsTest),
        Box::new(avcc_stream::AvccStreamTest),
        Box::new(ws::WsTest),
        Box::new(breakpoint::BreakpointTest),
        Box::new(perf_store::PerfStoreTest),
        Box::new(log_ring::LogRingTest),
        Box::new(loss::LossTest),
        Box::new(restart_budget::BudgetTest),
        Box::new(pool_plan::PoolPlanTest),
        Box::new(ext4_image::Ext4ImageTest),
        Box::new(sparse::SparseTest),
        Box::new(farm::FarmTest { ceiling: false }),
        Box::new(farm::FarmTest { ceiling: true }),
        Box::new(bundle::BundleTest),
        Box::new(image_caches::ImageCachesTest),
    ];
    tests.extend(native_libs::tests().map(|t| Box::new(t) as Box<dyn tear_host::ErasedTest>));
    tests.extend(native_threads::tests().map(|t| Box::new(t) as Box<dyn tear_host::ErasedTest>));
    tests.extend(x86serialize::tests().map(|t| Box::new(t) as Box<dyn tear_host::ErasedTest>));
    tests.extend(arm64_stub::tests().map(|t| Box::new(t) as Box<dyn tear_host::ErasedTest>));
    if let Err(err) = tear_host::serve_tests(tests) {
        eprintln!("simee-tear: {err}");
        std::process::exit(1);
    }
}

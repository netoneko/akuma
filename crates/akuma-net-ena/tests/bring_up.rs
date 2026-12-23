//! The whole ENA protocol, exercised against the simulated device:
//! bring-up, then the datapath, then every failure path this side of the
//! wire. Real hardware stays the acceptance test — this file establishes
//! that the *driver* does what the spec says, so an EC2 boot log only has to
//! answer for the hardware.

extern crate alloc;

use alloc::vec::Vec;

use akuma_net_ena::device::{Device, Error, TxError};
use akuma_net_ena::mem::{DmaMem, Mems};
use akuma_net_ena::model::Model;

const MAC: [u8; 6] = [0x06, 0x11, 0x22, 0x33, 0x44, 0x55];

fn bring_up() -> (Model, Device<akuma_net_ena::model::FakeRegs, akuma_net_ena::model::FakeMems>) {
    let model = Model::new(MAC);
    let dev = Device::bring_up(model.regs(), model.mems()).expect("bring-up on the model");
    (model, dev)
}

#[test]
fn bring_up_reads_identity_and_configures_the_queue_pair() {
    let (_model, dev) = bring_up();
    assert_eq!(dev.mac_addr(), MAC);
    assert!(dev.link_up(), "EC2 links are assumed up at bring-up");
    assert!(!dev.fatal());
    let info = dev.probe_info();
    assert_eq!(info.dma_width, 48);
    assert_eq!(info.max_mtu, 1500, "capped to the stack's MTU");
    assert_eq!(info.tx_depth, 64);
    assert_eq!(info.rx_depth, 64);
    assert_eq!(info.tx_sq_idx, 0);
    assert_eq!(info.rx_sq_idx, 1);
    assert_eq!(info.tx_db_off, 0x80);
    assert_eq!(info.rx_db_off, 0x84);
    assert!(info.aenq_configured);
}

#[test]
fn extended_queue_limits_cap_sq_and_cq_depths_per_direction() {
    let model = Model::new(MAC);
    model.enable_extended_queues();
    let mut dev = Device::bring_up(model.regs(), model.mems()).expect("extended queue bring-up");
    let info = dev.probe_info();
    assert_eq!(info.tx_depth, 32);
    assert_eq!(info.rx_depth, 16);

    let frame = [0x5a; 64];
    let mut received = [0; 2048];
    for _ in 0..65 {
        dev.transmit(&frame).expect("transmit");
        assert_eq!(dev.reclaim_tx(), 1);
        assert!(model.deliver_frame(&frame));
        assert_eq!(dev.poll_rx(&mut received), Ok(Some(frame.len())));
        assert_eq!(received[..frame.len()], frame);
    }
}

#[test]
fn a_frame_transmitted_is_captured_by_the_device() {
    let (model, mut dev) = bring_up();
    let frame: Vec<u8> = (0..64u8).collect();
    dev.transmit(&frame).expect("tx on an empty ring");
    // The device consumes descriptors on its doorbell (inside transmit), so
    // the frame is already captured.
    let captured = model.captured_tx();
    assert_eq!(captured.len(), 1);
    assert_eq!(captured[0], frame);
    // And the completion is reclaimable.
    assert_eq!(dev.reclaim_tx(), 1);
    assert_eq!(dev.reclaim_tx(), 0, "quiet ring");
}

#[test]
fn a_delivered_frame_comes_back_out_of_poll_rx() {
    let (model, mut dev) = bring_up();
    let frame: Vec<u8> = (0..100u8).map(|i| i ^ 0xa5).collect();
    assert!(model.deliver_frame(&frame), "device accepted the frame");
    let mut out = [0u8; 2048];
    let len = dev.poll_rx(&mut out).expect("rx poll").expect("a frame");
    assert_eq!(len, frame.len());
    assert_eq!(&out[..len], &frame[..]);
    // The ring is quiet now.
    assert_eq!(dev.poll_rx(&mut out).expect("rx poll"), None);
}

#[test]
fn phase_bits_survive_many_passes_over_both_rings() {
    let (model, mut dev) = bring_up();
    let mut out = [0u8; 2048];
    // More than three passes over the 64-deep rings: every phase flip both
    // sides track.
    for round in 0..(3 * 64 + 17) {
        let frame = vec![u8::try_from(round & 0xff).unwrap(); 60];
        dev.transmit(&frame).expect("tx");
        dev.reclaim_tx();
        assert!(model.deliver_frame(&frame), "device accepted frame {round}");
        let len = dev
            .poll_rx(&mut out)
            .expect("rx poll")
            .expect("a frame every round");
        assert_eq!(len, 60);
        assert_eq!(out[0], (round & 0xff) as u8);
    }
    assert_eq!(model.captured_tx().len(), 3 * 64 + 17);
}

#[test]
fn the_ring_backpresses_instead_of_overwriting() {
    let (model, mut dev) = bring_up();
    model.hold_tx(true);
    // Fill the ring: depth 64 in flight, then Full.
    let mut sent = 0;
    for i in 0..64 {
        match dev.transmit(&[i as u8; 60]) {
            Ok(()) => sent += 1,
            Err(TxError::Full) => break,
            Err(e) => panic!("unexpected {e:?}"),
        }
    }
    assert_eq!(sent, 64);
    assert_eq!(dev.transmit(&[0; 60]), Err(TxError::Full));
}

#[test]
fn tx_completions_can_arrive_out_of_order() {
    let (model, mut dev) = bring_up();
    let mut mems = model.mems();
    model.hold_tx(true);
    for _ in 0..64 {
        dev.transmit(&[0; 60]).unwrap();
    }

    // Request 1 completes before request 0. Both CQEs are in their first phase.
    mems.tx_cq().set32(0, (1 << 24) | 1);
    assert_eq!(dev.reclaim_tx(), 1);
    assert!(!dev.fatal());
    assert_eq!(dev.transmit(&[1; 60]), Err(TxError::Full));

    mems.tx_cq().set32(8, 1 << 24);
    assert_eq!(dev.reclaim_tx(), 1);
    dev.transmit(&[1; 60]).unwrap();
    dev.transmit(&[2; 60]).unwrap();
    assert_eq!(dev.transmit(&[3; 60]), Err(TxError::Full));
}

#[test]
fn duplicate_tx_completion_stops_the_datapath() {
    let (model, mut dev) = bring_up();
    let mut mems = model.mems();
    model.hold_tx(true);
    dev.transmit(&[0; 60]).unwrap();
    mems.tx_cq().set32(0, 1 << 24);
    mems.tx_cq().set32(8, 1 << 24);
    assert_eq!(dev.reclaim_tx(), 1);
    assert_eq!(dev.invalid_tx_req_id(), Some(0));
    assert_eq!(dev.transmit(&[1; 60]), Err(TxError::Fatal));
}

#[test]
fn oversized_frames_are_refused_before_any_dma() {
    let (model, mut dev) = bring_up();
    let big = [0u8; 2049];
    assert_eq!(dev.transmit(&big), Err(TxError::BadLength));
    assert!(model.captured_tx().is_empty());
}

#[test]
fn admin_silence_times_out() {
    let model = Model::new(MAC);
    model.fail_admin(true);
    let err = match Device::bring_up(model.regs(), model.mems()) {
        Err(e) => e,
        Ok(_) => panic!("bring-up must time out with a silent admin queue"),
    };
    // The first admin command (DEVICE_ATTRIBUTES) never completes.
    assert_eq!(err, Error::AdminTimeout);
    // And the virtual clock shows the advertised budget (10 × 100 ms) was
    // honored to the microsecond.
    assert_eq!(model.virt_us(), 1_000_000, "waited the advertised timeout");
}

#[test]
fn a_corrupted_rx_request_id_is_fatal_not_silent() {
    let (model, mut dev) = bring_up();
    model.corrupt_rx_req_id(true);
    let frame = [0u8; 60];
    assert!(model.deliver_frame(&frame));
    let mut out = [0u8; 2048];
    let err = dev.poll_rx(&mut out).expect_err("corrupted req_id");
    assert!(matches!(err, Error::InvalidRxReqId(1)), "got {err:?}");
    assert!(dev.fatal(), "the device is marked fatal");
    // And the datapath stays shut afterwards.
    assert_eq!(dev.poll_rx(&mut out), Err(Error::Fatal));
    assert_eq!(dev.transmit(&frame), Err(TxError::Fatal));
}

#[test]
fn an_aenq_fatal_event_marks_the_device() {
    let (model, mut dev) = bring_up();
    model.deliver_fatal();
    dev.poll_aenq();
    assert!(dev.fatal());
}

#[test]
fn aenq_link_changes_update_the_link_state() {
    let (model, mut dev) = bring_up();
    model.deliver_link_change(false);
    dev.poll_aenq();
    assert!(!dev.link_up());
    model.deliver_link_change(true);
    dev.poll_aenq();
    assert!(dev.link_up());
}

#[test]
fn a_frame_larger_than_the_scratch_is_dropped_but_reposted() {
    let (model, mut dev) = bring_up();
    let frame = [0x77u8; 2000];
    assert!(model.deliver_frame(&frame));
    let mut out = [0u8; 64];
    // Delivered as an explicit drop (Some(0)), not an error: the descriptor
    // was consumed and re-posted, so the ring keeps moving.
    assert_eq!(dev.poll_rx(&mut out).expect("rx poll"), Some(0));
    // The refill really happened: the device's next descriptor (slot 1) is
    // still deliverable, and the drop did not stall the ring.
    assert!(model.deliver_frame(&frame));
    assert_eq!(dev.poll_rx(&mut out).expect("rx poll"), Some(0));
}



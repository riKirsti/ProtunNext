use protun_next::{
    framing::{Decoder, Encoder},
    packet::PacketPool,
};

#[test]
fn partitioning_never_changes_packets_or_prediction_context() {
    let mut pool = PacketPool::new(2, 16399).unwrap();
    let mut tx = Encoder::default();
    let mut input = Vec::new();
    let mut expected = Vec::new();
    for (i, len) in [32, 40, 64, 1500, 16383, 16399, 32, 40]
        .into_iter()
        .enumerate()
    {
        let mut packet = pool.take().unwrap();
        let data = &mut packet.writable()[..len];
        data.fill(i as u8);
        data[..8].copy_from_slice(&[4, 0, 0, 0, 1, 0, 0, 0]);
        data[8..16].copy_from_slice(&(u64::MAX - 3).wrapping_add(i as u64).to_le_bytes());
        expected.push(data.to_vec());
        packet.set_len(len).unwrap();
        tx.frame(&mut packet).unwrap();
        input.extend_from_slice(packet.data());
        pool.recycle(packet).unwrap();
    }
    for chunk in (1..=128).chain([1499, 1500, 1501, 16382, 16383, 16384, 16385, input.len()]) {
        let mut rx = Decoder::new(16385).unwrap();
        let mut output = pool.take().unwrap();
        let mut packets = 0;
        for mut part in input.chunks(chunk) {
            while !part.is_empty() {
                let before = part.len();
                if rx.decode_from(&mut part, &mut output).unwrap() {
                    assert_eq!(output.data(), expected[packets]);
                    packets += 1;
                }
                assert!(part.len() < before);
            }
        }
        assert_eq!(rx.buffered(), 0);
        assert_eq!(packets, expected.len());
        pool.recycle(output).unwrap();
    }
}

#[test]
fn all_unseeded_headers_either_request_the_correct_body_or_poison_until_reset() {
    let mut pool = PacketPool::new(1, 16399).unwrap();
    let mut output = pool.take().unwrap();
    let mut rx = Decoder::new(16385).unwrap();
    for field in 0..=u16::MAX {
        rx.reset();
        let header = field.to_be_bytes();
        let mut input = header.as_slice();
        if (16..=16383).contains(&field) {
            assert!(!rx.decode_from(&mut input, &mut output).unwrap());
            assert_eq!(rx.buffered(), 2);
        } else {
            assert!(rx.decode_from(&mut input, &mut output).is_err());
            assert!(rx.feed(&[0, 16]).is_err());
        }
    }
}

#[test]
fn shrinking_and_consuming_does_not_leave_recycled_payload() {
    let mut pool = PacketPool::new(1, 4096).unwrap();
    for len in (1..4096).step_by(17) {
        let mut p = pool.take().unwrap();
        p.writable()[..len].fill(0x5a);
        p.set_len(len).unwrap();
        p.consume(len / 2).unwrap();
        p.set_len(1).unwrap();
        pool.recycle(p).unwrap();
        let mut q = pool.take().unwrap();
        assert!(q.writable()[..len].iter().all(|b| *b == 0));
        pool.recycle(q).unwrap();
    }
}

use super::*;

#[test]
fn publication_clock_is_batched_and_does_not_rewrite_acquired_records() {
    let (mut producer, mut consumer) = split(Arc::new(UiLines::new()));
    let push = |producer: &mut Producer, byte, at| {
        assert_eq!(
            producer
                .read(
                    |bytes| {
                        bytes[0] = byte;
                        Ok(1)
                    },
                    || at
                )
                .unwrap(),
            Some(1)
        );
    };
    push(&mut producer, b'a', 1);
    push(&mut producer, b'b', 2);
    assert!(producer.publish(|| 100));
    assert!(!producer.publish(|| panic!("empty batch read the clock")));
    let mut bytes = [0; READ_SIZE];
    let first = consumer.read(&mut bytes).unwrap();
    assert_eq!((bytes[0], first.at, first.published), (b'a', 1, 100));
    push(&mut producer, b'c', 3);
    assert!(producer.publish(|| 200));
    let second = consumer.read(&mut bytes).unwrap();
    assert_eq!((bytes[0], second.at, second.published), (b'b', 2, 100));
    let third = consumer.read(&mut bytes).unwrap();
    assert_eq!((bytes[0], third.at, third.published), (b'c', 3, 200));
}

#[test]
fn order_wrap_and_backpressure_stress_with_no_endpoint_allocations() {
    let wake = crate::wake::UiWake::new().unwrap();
    let lines = Arc::clone(&wake.notifier.lines);
    let notifier = Arc::clone(&wake.notifier);
    // Cross the u64 counter boundary as well as many physical wraps.
    let base = u64::MAX - (CAPACITY * 2) as u64 + 1;
    lines.head.value.store(base, Ordering::Relaxed);
    lines.doorbell.tail.store(base, Ordering::Relaxed);
    let (mut producer, mut consumer) = with_capacity(lines, 4096);
    let writer = std::thread::spawn(move || {
        let (_, allocations) = crate::alloc_count::count_allocations(|| {
            for index in 0..10_000u64 {
                let len = (index as usize * 31) % READ_SIZE + 1;
                loop {
                    if producer
                        .read(
                            |bytes| {
                                bytes[..len].fill(index as u8);
                                Ok(len)
                            },
                            || index,
                        )
                        .unwrap()
                        .is_some()
                    {
                        break;
                    }
                    if producer.publish(|| 0) {
                        notifier.notify_input();
                    }
                    std::thread::yield_now();
                }
                if index % 4 == 3 && producer.publish(|| 0) {
                    notifier.notify_input();
                }
            }
            if producer.publish(|| 0) {
                notifier.notify_input();
            }
        });
        allocations
    });
    let (_, allocations) = crate::alloc_count::count_allocations(|| {
        let mut bytes = [0; READ_SIZE];
        for index in 0..10_000u64 {
            let record = loop {
                if let Some(record) = consumer.read(&mut bytes) {
                    break record;
                }
                // Drain, acquire a fresh tail, then enter the kernel. A
                // publication at either edge must retain data or a byte.
                wake.consume().unwrap();
                if !consumer.ready() {
                    assert!(wake.poll(std::time::Duration::from_secs(5)).unwrap());
                }
            };
            assert_eq!(record.at, index);
            let len = (index as usize * 31) % READ_SIZE + 1;
            assert_eq!(record.len as usize, len);
            assert!(bytes[..len].iter().all(|&byte| byte == index as u8));
        }
        assert!(!consumer.ready());
    });
    assert_eq!(allocations, 0);
    assert_eq!(writer.join().unwrap(), 0);
}

#[test]
fn batch_is_invisible_until_publish_and_would_block_keeps_prior_data() {
    let lines = Arc::new(UiLines::new());
    let (mut producer, mut consumer) = split(lines);
    let mut bytes = [0; READ_SIZE];
    assert_eq!(
        producer
            .read(
                |out| {
                    out[0] = 42;
                    Ok(1)
                },
                || 7
            )
            .unwrap(),
        Some(1)
    );
    assert!(consumer.read(&mut bytes).is_none());
    assert_eq!(
        producer
            .read(
                |_| Err(io::ErrorKind::WouldBlock.into()),
                || panic!("failed read has no timestamp")
            )
            .unwrap_err()
            .kind(),
        io::ErrorKind::WouldBlock
    );
    assert!(producer.publish(|| 0));
    assert!(!producer.publish(|| 0));
    assert_eq!(consumer.read(&mut bytes).unwrap().at, 7);
    assert_eq!(bytes[0], 42);
    assert!(consumer.read(&mut bytes).is_none());
}

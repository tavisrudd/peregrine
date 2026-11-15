use super::*;

#[test]
fn counts_only_the_current_thread() {
    let (vector, count) = count_allocations(|| Vec::<u8>::with_capacity(64));
    assert_eq!(count, 1);
    drop(vector);
    let (_, count) = count_allocations(|| {
        std::thread::spawn(|| (0..100).map(|_| Box::new(1u64)).collect::<Vec<_>>().len())
            .join()
            .unwrap()
    });
    // Spawning and joining allocate on this thread; the hundred boxes do not.
    assert!(count < 100, "counted {count} allocations");
    let mut buffer = Vec::<u8>::with_capacity(64);
    let ((), count) = count_allocations(|| buffer.extend_from_slice(&[1; 32]));
    assert_eq!(count, 0);
}

#[test]
fn linear_time_check_passes_linear_work_and_fails_quadratic_work() {
    let spin = |steps: usize| {
        let mut sum = 0usize;
        for step in 0..steps {
            sum = std::hint::black_box(sum.wrapping_add(step));
        }
        sum
    };
    assert_linear_time("a loop", 20_000_000, |size| {
        spin(size);
    });
    let result = std::panic::catch_unwind(|| {
        assert_linear_time("nested loops", 4_000, |size| {
            for _ in 0..size {
                spin(size);
            }
        })
    });
    assert!(result.is_err(), "quadratic work passed");
}

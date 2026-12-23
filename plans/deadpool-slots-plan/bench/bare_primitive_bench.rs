// Paste into `mod tests` of crates/deadpool/src/managed/slots.rs and run with:
//   cargo test --release --features rt_tokio_1 --lib -- --ignored --nocapture bench_cycle
// (For the semaphore based `Slots` use `try_acquire()` + `permit.pop(QueueMode::Fifo)` instead.)

    /// Cost of one uncontended acquire/release cycle of the bare primitive.
    #[test]
    #[ignore]
    fn bench_cycle() {
        fn run<const N: usize>() {
            #[derive(Debug)]
            struct Obj<const N: usize>([usize; N]);
            const CYCLES: usize = 2_000_000;
            let slots = Slots::new(16);
            let (mut permit, idle) = slots.try_acquire(FIFO).unwrap();
            assert!(idle.is_none());
            assert!(permit.occupy().is_none());
            permit.lease();
            assert!(slots.release(Obj([1; N])).is_none());
            let mut best = f64::MAX;
            for _ in 0..40 {
                let start = std::time::Instant::now();
                for _ in 0..CYCLES {
                    let (permit, obj) = std::hint::black_box(&slots).try_acquire(FIFO).unwrap();
                    let obj = obj.unwrap();
                    permit.lease();
                    let obj = std::hint::black_box(obj);
                    assert!(slots.release(obj).is_none());
                }
                best = best.min(start.elapsed().as_nanos() as f64 / CYCLES as f64);
            }
            println!("BENCH object of {:>3} bytes: {best:.1} ns", N * 8);
        }
        run::<0>();
        run::<1>();
        run::<6>();
        run::<16>();
    }


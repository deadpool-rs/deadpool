//! Single-threaded cost of one get/return cycle for several variants of
//! deadpool. Reports the best and the median of many short repeats so that
//! the numbers are usable even if the machine isn't perfectly quiet.
//!
//! Environment: `HOT_REPEATS` (default 60), `HOT_PASSES` (default 3)
use std::{future::Future, time::Instant};

macro_rules! variant {
    ($name:ident, $krate:ident) => {
        mod $name {
            use std::sync::Arc;

            pub struct Manager;

            impl ::$krate::managed::Manager for Manager {
                type Type = ();
                type Error = ();
                async fn create(&self) -> Result<(), ()> {
                    Ok(())
                }
                async fn recycle(
                    &self,
                    _: &mut (),
                    _: &::$krate::managed::Metrics,
                ) -> ::$krate::managed::RecycleResult<()> {
                    Ok(())
                }
            }

            pub struct BigManager;

            impl ::$krate::managed::Manager for BigManager {
                type Type = [u64; 16];
                type Error = ();
                async fn create(&self) -> Result<[u64; 16], ()> {
                    Ok([7; 16])
                }
                async fn recycle(
                    &self,
                    _: &mut [u64; 16],
                    _: &::$krate::managed::Metrics,
                ) -> ::$krate::managed::RecycleResult<()> {
                    Ok(())
                }
            }

            type Pool = ::$krate::managed::Pool<Manager>;
            type BigPool = ::$krate::managed::Pool<BigManager>;

            /// One task, the object is always available.
            pub async fn uncontended(cycles: usize) {
                let pool = Pool::builder(Manager).max_size(16).build().unwrap();
                for _ in 0..cycles {
                    drop(std::hint::black_box(pool.get().await.unwrap()));
                }
            }

            /// Same as `uncontended` with a 128 byte object.
            pub async fn uncontended_big(cycles: usize) {
                let pool = BigPool::builder(BigManager).max_size(16).build().unwrap();
                for _ in 0..cycles {
                    drop(std::hint::black_box(pool.get().await.unwrap()));
                }
            }

            /// 4 tasks share 2 objects and yield while holding one. Every
            /// cycle has to wait and is served by a returned object. As
            /// this runs on one thread there is no lock contention.
            pub async fn handoff(cycles: usize) {
                const TASKS: usize = 4;
                let pool = Arc::new(Pool::builder(Manager).max_size(2).build().unwrap());
                let handles: Vec<_> = (0..TASKS)
                    .map(|_| {
                        let pool = pool.clone();
                        tokio::spawn(async move {
                            for _ in 0..cycles / TASKS {
                                let obj = pool.get().await.unwrap();
                                tokio::task::yield_now().await;
                                drop(obj);
                            }
                        })
                    })
                    .collect();
                for handle in handles {
                    handle.await.unwrap();
                }
            }
        }
    };
}

// See setup.sh for what each variant consists of.
variant!(released, deadpool_0_13);
variant!(next, deadpool_next);
variant!(nextfast, deadpool_nextfast);
variant!(nextboxed, deadpool_nextboxed);
variant!(proto, deadpool_proto);
variant!(protofast, deadpool_protofast);
variant!(protoboxed, deadpool_protoboxed);
variant!(aot, deadpool_aot);
variant!(aot32, deadpool_aot32);
variant!(aot32c, deadpool_aot32c);
variant!(protoalign, deadpool_protoalign);
variant!(aotalign, deadpool_aotalign);
variant!(aotstatus, deadpool_aotstatus);
variant!(aotalignstatus, deadpool_aotalignstatus);
variant!(aotfast, deadpool_aotfast);
variant!(aotsignal, deadpool_aotsignal);
variant!(aotsigfast, deadpool_aotsigfast);
variant!(aotalignsigfast, deadpool_aotalignsigfast);
variant!(aotsighint, deadpool_aotsighint);
variant!(aotalignsighint, deadpool_aotalignsighint);
variant!(aotsighintc, deadpool_aotsighintc);
variant!(aotqueued, deadpool_aotqueued);
variant!(aotdeliver, deadpool_aotdeliver);
variant!(aotspin, deadpool_aotspin);
variant!(aotpl, deadpool_aotpl);

const CYCLES: usize = 400_000;

fn env(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

/// Returns the best and the median time of one cycle in nanoseconds.
fn measure<F: Future<Output = ()>>(repeats: usize, f: impl Fn(usize) -> F) -> (f64, f64) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    rt.block_on(f(CYCLES));
    let mut ns: Vec<f64> = (0..repeats)
        .map(|_| {
            let start = Instant::now();
            rt.block_on(f(CYCLES));
            start.elapsed().as_nanos() as f64 / CYCLES as f64
        })
        .collect();
    ns.sort_by(f64::total_cmp);
    (ns[0], ns[ns.len() / 2])
}

fn main() {
    let repeats = env("HOT_REPEATS", 60).max(1);
    println!(
        "{:<16} {:<11} {:>8} {:>8}",
        "scenario", "variant", "best", "median"
    );
    // The variants are interleaved so that drift hits all of them alike.
    for _ in 0..env("HOT_PASSES", 3) {
        macro_rules! rows {
            ($scenario:ident: $($name:ident),*) => {$(
                let (best, median) = measure(repeats, $name::$scenario);
                println!(
                    "{:<16} {:<11} {:>6.1}ns {:>6.1}ns",
                    stringify!($scenario),
                    stringify!($name),
                    best,
                    median
                );
            )*};
        }
        rows!(uncontended: released, next, nextfast, nextboxed, proto, protofast, protoboxed, aot, aot32, aot32c, protoalign, aotalign, aotstatus, aotalignstatus, aotfast, aotsignal, aotsigfast, aotalignsigfast, aotsighint, aotalignsighint, aotsighintc, aotqueued, aotdeliver, aotspin, aotpl);
        rows!(uncontended_big: released, next, nextfast, nextboxed, proto, protofast, protoboxed, aot, aot32, aot32c, protoalign, aotalign, aotstatus, aotalignstatus, aotfast, aotsignal, aotsigfast, aotalignsigfast, aotsighint, aotalignsighint, aotsighintc, aotqueued, aotdeliver, aotspin, aotpl);
        rows!(handoff: released, next, nextfast, nextboxed, proto, protofast, protoboxed, aot, aot32, aot32c, protoalign, aotalign, aotstatus, aotalignstatus, aotfast, aotsignal, aotsigfast, aotalignsigfast, aotsighint, aotalignsighint, aotsighintc, aotqueued, aotdeliver, aotspin, aotpl);
    }
}

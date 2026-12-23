# Plan: Performance-Optimierungen im Crate `deadpool`

**Repo:** https://github.com/deadpool-rs/deadpool, Basis-Commit `f4efd12` (main)
**Crate:** `crates/deadpool` (Version 0.13.1, edition 2024, **MSRV 1.85**)
**Ziel:** Kosten eines `get()` + Drop auf dem Fast Path senken, also wenn sofort ein Objekt verfügbar ist. Das öffentliche Verhalten bleibt unverändert.

## Randbedingungen (unbedingt einhalten)

- **MSRV 1.85:** keine Let-Chains (`if a && let Some(x) = …`), die erst seit 1.88 stabil sind.
- **Keine API-Änderungen:** keine neuen öffentlichen Items, keine geänderten Signaturen.
- **Fehlersemantik bleibt identisch:** Insbesondere muss `PoolError::NoRuntimeSpecified` weiterhin kommen, wenn ein Wait-Timeout ohne Runtime konfiguriert ist, auch wenn sofort ein Permit frei wäre.
- `#![forbid(unsafe_code)]` gilt, also kein `unsafe`.
- Jeden Schritt einzeln umsetzen, danach bauen und testen (siehe „Verifikation“).

## Referenzmessung (Single-Task, pro get+drop, 2 vCPUs)

| Benchmark | vorher | nachher (Prototyp) |
|---|---|---|
| managed `get` | 262 ns | 193 ns |
| managed `get` mit wait+recycle Timeout | 468 ns | 210 ns |
| unmanaged `get` | 159 ns | 118 ns |
| unmanaged bench `use_pool` | 141 ms | 120 ms |

---

## Schritt 0: Baseline-Benchmark anlegen

**Datei neu:** `crates/deadpool/benches/hotpath.rs`

```rust
//! Single-task micro benchmarks measuring the cost of one get/return cycle.
use criterion::{Criterion, criterion_group, criterion_main};
use deadpool::managed::{Metrics, RecycleResult};

type MPool = deadpool::managed::Pool<Manager>;

struct Manager;

impl deadpool::managed::Manager for Manager {
    type Type = ();
    type Error = ();
    async fn create(&self) -> Result<(), ()> {
        Ok(())
    }
    async fn recycle(&self, _: &mut (), _: &Metrics) -> RecycleResult<()> {
        Ok(())
    }
}

fn bench(c: &mut Criterion) {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();

    let managed = MPool::builder(Manager).max_size(16).build().unwrap();
    c.bench_function("hotpath/managed_get_drop", |b| {
        b.to_async(&rt).iter(|| async {
            drop(managed.get().await.unwrap());
        })
    });

    let managed_timeout = MPool::builder(Manager)
        .max_size(16)
        .runtime(deadpool::Runtime::Tokio1)
        .wait_timeout(Some(std::time::Duration::from_secs(5)))
        .recycle_timeout(Some(std::time::Duration::from_secs(5)))
        .build()
        .unwrap();
    c.bench_function("hotpath/managed_get_drop_timeouts", |b| {
        b.to_async(&rt).iter(|| async {
            drop(managed_timeout.get().await.unwrap());
        })
    });

    let unmanaged = deadpool::unmanaged::Pool::from(vec![(); 16]);
    c.bench_function("hotpath/unmanaged_get_drop", |b| {
        b.to_async(&rt).iter(|| async {
            drop(unmanaged.get().await.unwrap());
        })
    });
    c.bench_function("hotpath/unmanaged_try_get_drop", |b| {
        b.iter(|| drop(unmanaged.try_get().unwrap()))
    });
}

criterion_group!(benches, bench);
criterion_main!(benches);
```

**`crates/deadpool/Cargo.toml`:** am Ende ergänzen:

```toml
[[bench]]
name = "hotpath"
harness = false
```

Danach die Baseline **vor** allen Codeänderungen speichern:

```sh
cd crates/deadpool
cargo bench --features rt_tokio_1 --bench hotpath --bench unmanaged -- --save-baseline main
```

---

## Schritt 1: managed: `try_acquire()`-Fast-Path vor `acquire().await`

**Datei:** `crates/deadpool/src/managed/pool.rs`, Methode `Pool::timeout_get`

**Warum:** Das `Acquire`-Future von Tokio kostet allein etwa 160 Instruktionen (Coop-Budget, Waiter-Node, Drop). Mit Wait-Timeout kommt außerdem ein Tokio-Timer dazu (`Instant::now()` plus Sleep-Setup). `try_acquire()` ist dagegen ein einzelner CAS. Die Semantik bleibt gleich, weil der erste Poll von `acquire()` intern ebenfalls zuerst einen CAS versucht. Wartende Tasks bekommen Permits in `add_permits` direkt zugewiesen, es wird also nicht vorgedrängelt.

**Ersetzen:** den Block ab `let permit = if non_blocking {` bis vor `let inner_obj = loop {` durch:

```rust
        // Keep reporting a missing runtime even if the fast path below
        // would succeed without needing a timer.
        if !non_blocking && timeouts.wait.is_some() && self.inner.runtime.is_none() {
            return Err(PoolError::NoRuntimeSpecified);
        }

        // Fast path: try to grab a permit without creating an `Acquire`
        // future (and possibly a timer). This is semantically the same as the
        // first poll of `Semaphore::acquire()` which also starts with a
        // non-blocking attempt.
        let permit = match self.inner.semaphore.try_acquire() {
            Ok(permit) => permit,
            Err(TryAcquireError::Closed) => return Err(PoolError::Closed),
            Err(TryAcquireError::NoPermits) if non_blocking => {
                return Err(PoolError::Timeout(TimeoutType::Wait));
            }
            Err(TryAcquireError::NoPermits) => {
                apply_timeout(
                    self.inner.runtime,
                    TimeoutType::Wait,
                    timeouts.wait,
                    async {
                        self.inner
                            .semaphore
                            .acquire()
                            .await
                            .map_err(|_| PoolError::Closed)
                    },
                )
                .await?
            }
        };
```

Die `non_blocking`-Berechnung davor bleibt unverändert. Der `users_guard` wird vorher angelegt, frühe `return`s dekrementieren `users` also korrekt.

**Bekannter Nebeneffekt (im PR erwähnen):** Ein unkontendiertes `get()` verbraucht kein Tokio-Coop-Budget mehr.

---

## Schritt 2: managed: Future in `apply_timeout` einmal pollen, bevor der Timer entsteht

**Datei:** `crates/deadpool/src/managed/pool.rs`, freie Funktion `apply_timeout`

**Warum:** Ein Future, das sofort fertig ist, braucht keinen Timer. Das betrifft z. B. ein synchrones `Manager::recycle`, etwa `RecyclingMethod::Fast` in deadpool-postgres, sowie den `create`- und `acquire`-Pfad. Der Timer-Aufbau kostet rund 100 ns.

**Imports anpassen** (im `use std::{…}`-Block):

```rust
    future::{Future, poll_fn},
    marker::PhantomData,
    pin::pin,
    // …
    task::Poll,
    time::Duration,
```

**Arm `(Some(runtime), Some(duration))` ersetzen durch:**

```rust
        (Some(runtime), Some(duration)) => {
            // Poll the future once before setting up the timer. Many futures
            // (e.g. acquiring an uncontended semaphore or a synchronous
            // `Manager::recycle` implementation) complete immediately and
            // don't need the (comparatively expensive) timer at all.
            let mut future = pin!(future);
            if let Poll::Ready(result) =
                poll_fn(|cx| Poll::Ready(future.as_mut().poll(cx))).await
            {
                return result.map_err(Into::into);
            }
            timeout(runtime, duration, future)
                .await
                .ok_or(PoolError::Timeout(timeout_type))?
                .map_err(Into::into)
        }
```

Die Arme `(_, None)` und `(None, Some(_))` bleiben unverändert. Im Fehlerfall ohne Runtime wird also weiterhin nicht gepollt.

**Hinweis:** Die Deadline beginnt erst nach dem ersten Poll. Das ist vernachlässigbar, gehört aber in die PR-Beschreibung.

---

## Schritt 3: managed: Hook-Futures überspringen, wenn keine Hooks registriert sind

**Datei:** `crates/deadpool/src/managed/hooks.rs`, in `impl<M: Manager> HookVec<M>` ergänzen:

```rust
    /// Returns `true` if no hooks are registered. Callers use this to skip
    /// creating and polling the [`HookVec::apply`] future entirely.
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.vec.is_empty()
    }
```

**Datei:** `crates/deadpool/src/managed/pool.rs`

In `try_recycle` beide Hook-Aufrufe (`pre_recycle`, `post_recycle`) nach diesem Muster umbauen:

```rust
        // Skip the hook future entirely if no hooks are registered
        let hooks = &self.inner.hooks.pre_recycle;
        if !hooks.is_empty() && hooks.apply(inner).await.is_err() {
            // TODO log pre_recycle error
            return Ok(None);
        }
```

(Für `post_recycle` analog, inklusive Kommentar `// TODO log post_recycle error`.)

In `try_create` ohne Let-Chain, wegen MSRV:

```rust
        let hooks = &self.inner.hooks.post_create;
        if !hooks.is_empty() {
            if let Err(e) = hooks.apply(unready_obj.inner()).await {
                return Err(PoolError::PostCreateHook(e));
            }
        }
```

Falls Clippy hier `collapsible_if` meldet: `#[allow(clippy::collapsible_if)]` mit Kommentar „MSRV 1.85, no let-chains“ ergänzen.

---

## Schritt 4: unmanaged: `is_closed()` ohne CAS

**Datei:** `crates/deadpool/src/unmanaged/mod.rs`, `impl<T> PoolInner<T>`

**Warum:** `try_acquire_many(0)` führt in Tokio einen CAS auf das Semaphore-Wort aus, und zwar bei **jeder** Objekt-Rückgabe (über `Drop` → `clean_up()`). `Semaphore::is_closed()` ist dagegen ein einfacher Load. Der managed Pool nutzt `is_closed()` bereits, an der Mindestversion von Tokio ändert sich also nichts.

```rust
    fn is_closed(&self) -> bool {
        self.semaphore.is_closed()
    }
```

---

## Schritt 5: unmanaged: `try_acquire()`-Fast-Path und Deduplizierung

**Datei:** `crates/deadpool/src/unmanaged/mod.rs`

1. Import: `use tokio::sync::{Semaphore, SemaphorePermit, TryAcquireError};`
2. Neue private Methode in `impl<T> Pool<T>`:

```rust
    /// Pops an object from the queue after a semaphore permit was acquired.
    fn take_object(&self, permit: SemaphorePermit<'_>) -> Object<T> {
        let inner = self.inner.as_ref();
        let obj = {
            let mut queue = inner.queue.lock().unwrap();
            queue.pop().unwrap()
        };
        permit.forget();
        let _ = inner.available.fetch_sub(1, Ordering::Relaxed);
        Object {
            pool: Arc::downgrade(&self.inner),
            obj: Some(obj),
        }
    }
```

3. In `try_get` und am Ende von `timeout_get` den duplizierten Pop/forget/fetch_sub/Object-Block durch `Ok(self.take_object(permit))` ersetzen.
4. Am Anfang von `timeout_get` direkt nach `let inner = self.inner.as_ref();` einfügen:

```rust
        // Fast path: if an object is available right away there is no need
        // to create an `Acquire` future or a timer.
        if duration.is_none() || inner.config.runtime.is_some() {
            match inner.semaphore.try_acquire() {
                Ok(permit) => return Ok(self.take_object(permit)),
                Err(TryAcquireError::Closed) => return Err(PoolError::Closed),
                Err(TryAcquireError::NoPermits) => {}
            }
        }
```

Die Bedingung sorgt dafür, dass `Some(d)` ohne Runtime weiterhin `NoRuntimeSpecified` liefert. Die Tests `tests/unmanaged_timeout.rs` prüfen genau das.

---

## Verifikation (nach jedem Schritt und am Ende)

```sh
cd crates/deadpool
cargo fmt
cargo clippy --all-features --all-targets      # keine neuen Warnungen
cargo test --features rt_tokio_1,rt_async-std_1,rt_smol_2,serde
cargo +1.85 check --all-features              # MSRV, falls Toolchain vorhanden
cargo bench --features rt_tokio_1 --bench hotpath --bench unmanaged -- --baseline main
```

**Erwartung:**
- Alle Tests grün, besonders `managed_cancellation`, `managed_timeout`, `unmanaged_timeout` und `managed_resize`.
- `hotpath/managed_get_drop_timeouts` liegt etwa gleichauf mit `hotpath/managed_get_drop`.
- Die anderen Hotpath-Werte sinken um 10–25 %.

Die Multi-Worker-Benchmarks (`--bench managed`) streuen stark. Sie sollten sich nicht verschlechtern, sind aber als Beleg wenig aussagekräftig.

## Commit

Ein Commit, z. B.:

```
perf(deadpool): avoid timers and Acquire futures on the fast path
```

Body: die fünf Punkte oben. Im PR die zwei Nebeneffekte nennen: kein Coop-Budget auf dem Fast Path, Deadline startet nach dem ersten Poll.

---

## Optional / bewusst nicht Teil dieses Plans

Diese Punkte nur nach Rücksprache umsetzen, da sie Semantik oder Design betreffen:

1. **`Object` hält `Arc` statt `Weak`:** Das spart pro Zyklus Downgrade und Upgrade (vier atomare RMWs, geschätzt 15–20 ns). Allerdings halten Objekte dann Pool und Manager am Leben, das ist also eine Verhaltensänderung.
2. **Cache-Line-Padding** für Arc-Zähler, `slots`-Mutex, `users` und `semaphore` in `PoolInner` gegen False Sharing. Nur sinnvoll mit Messung auf einer Maschine mit vielen Kernen.
3. **`Pool::retain` linear machen:** `VecDeque::remove(i)` in der Schleife ist O(n²) unter dem Lock. Besser wäre, einmal zu drainen und dabei in „behalten“ und „entfernt“ zu partitionieren. Außerdem lockt `self.status()` am Anfang die Mutex ein zweites Mal, stattdessen `guard.size` verwenden.
4. **`resize` beim Verkleinern:** `slots.vec.shrink_to(max_size)` statt die `VecDeque` neu aufzubauen.

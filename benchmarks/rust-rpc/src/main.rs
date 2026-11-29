mod transport;

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tokio::sync::broadcast;

use transport::{Kind, Link, Session, start};

mod pb {
    tonic::include_proto!("benchmark");
}

use pb::{Ack, Drawing, Recovery, Settings, Snapshot, request::Method, response::Message};

type Event = (u64, Message);
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

struct Board {
    state: Mutex<Snapshot>,
    events: broadcast::Sender<Event>,
}

impl Board {
    fn new() -> Self {
        Self {
            state: Mutex::new(Snapshot::default()),
            events: broadcast::channel(16).0,
        }
    }

    fn call(&self, sender: u64, method: Method) -> Message {
        let mut state = self.state.lock().unwrap();
        let event = match method {
            Method::Settings(settings) => {
                state.show_score = settings.show_score;
                state.show_answer = settings.show_answer;
                Message::Settings(settings)
            }
            Method::Submit(drawing) => {
                state.data_url.clone_from(&drawing.data_url);
                Message::Drawing(drawing)
            }
            Method::Recover(recovery) => {
                return Message::Snapshot(Snapshot {
                    student_id: recovery.student_id,
                    ..state.clone()
                });
            }
        };
        let _ = self.events.send((sender, event));
        Message::Ack(Ack { success: true })
    }
}

struct Workload {
    teacher: Session,
    student: Session,
    index: [usize; 3],
}

impl Workload {
    fn method(&mut self, workload: usize, images: &[String; 2]) -> Method {
        self.index[workload] += 1;
        match workload {
            0 => Method::Settings(Settings {
                show_score: self.index[0] % 2 == 1,
                show_answer: true,
            }),
            1 => Method::Submit(Drawing {
                data_url: images[self.index[1] % 2].clone(),
            }),
            2 => Method::Recover(Recovery { student_id: 1 }),
            _ => unreachable!(),
        }
    }

    async fn run(
        &mut self,
        workload: usize,
        images: &[String; 2],
    ) -> Result<(Duration, Option<Duration>)> {
        let method = self.method(workload, images);
        let expected = method.clone();
        let start = Instant::now();
        let reply = match expected {
            Method::Settings(value) => {
                let (reply, event) =
                    tokio::try_join!(self.teacher.call(method), self.student.event(start))?;
                let elapsed = start.elapsed();
                assert_eq!(reply, Message::Ack(Ack { success: true }));
                assert_eq!(event.0, Message::Settings(value));
                return Ok((elapsed, Some(event.1)));
            }
            Method::Submit(value) => {
                let (reply, event) =
                    tokio::try_join!(self.student.call(method), self.teacher.event(start))?;
                let elapsed = start.elapsed();
                assert_eq!(reply, Message::Ack(Ack { success: true }));
                assert_eq!(event.0, Message::Drawing(value));
                return Ok((elapsed, Some(event.1)));
            }
            Method::Recover(_) => self.student.call(method).await?,
        };
        let elapsed = start.elapsed();
        assert_eq!(
            reply,
            Message::Snapshot(Snapshot {
                student_id: 1,
                show_score: self.index[0] % 2 == 1,
                show_answer: self.index[0] > 0,
                data_url: images[self.index[1] % 2].clone(),
            })
        );
        Ok((elapsed, None))
    }
}

fn env_count(name: &str, fallback: usize) -> Result<usize> {
    match std::env::var(name) {
        Ok(value) => Ok(value.parse()?),
        Err(std::env::VarError::NotPresent) => Ok(fallback),
        Err(error) => Err(error.into()),
    }
}

fn percentile<T: Ord + Copy>(mut values: Vec<T>, pct: usize) -> T {
    values.sort_unstable();
    values[(values.len() * pct).div_ceil(100) - 1]
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
async fn main() -> Result<()> {
    let rounds = env_count("BENCH_ROUNDS", 8)?;
    let batch = env_count("BENCH_BATCH", 500)?;
    let warmup = env_count("BENCH_WARMUP", 300)?;
    let start_order = env_count("BENCH_START", 0)? % 2;
    let repetitions = env_count("BENCH_DRAWING_REPEATS", 1600)?;
    assert!(rounds > 0 && batch > 0 && repetitions > 0 && repetitions <= 30000);
    let images =
        ["AAAA", "BBBB"].map(|text| format!("data:image/png;base64,{}", text.repeat(repetitions)));
    let buffered = std::env::var("BENCH_BUFFERED").as_deref() == Ok("1");
    let links = [Arc::new(Link::default()), Arc::new(Link::default())];
    let mut direct = [
        start(Kind::Prpc, buffered, None).await?,
        start(Kind::Grpc, false, None).await?,
    ];
    let mut proxied = [
        start(Kind::Prpc, buffered, Some(links[0].clone())).await?,
        start(Kind::Grpc, false, Some(links[1].clone())).await?,
    ];
    let mut report = serde_json::Map::new();
    for (workload, name) in ["settings", "drawing", "recovery"].into_iter().enumerate() {
        let mut timings = [Vec::new(), Vec::new()];
        let mut traffic = [Vec::new(), Vec::new()];
        // Keep the proxy and its socket handoffs out of the latency measurements.
        for (peers, counts) in [(&mut direct, None), (&mut proxied, Some(&links))] {
            for round in 0..=rounds {
                for i in 0..2 {
                    let index = (i + round + start_order) % 2;
                    let session = &mut peers[index];
                    let link = counts.map(|links| &links[index]);
                    for _ in 0..if round == 0 { warmup } else { batch } {
                        let before = link.map(|link| link.bytes());
                        let (duration, peer) = tokio::time::timeout(
                            Duration::from_secs(5),
                            session.run(workload, &images),
                        )
                        .await??;
                        if round == 0 {
                            continue;
                        }
                        if let Some((link, (up, down))) = link.zip(before) {
                            let (after_up, after_down) = link.bytes();
                            traffic[index].push((after_up - up, after_down - down));
                        } else {
                            timings[index].push((duration.as_nanos(), peer.map(|x| x.as_nanos())));
                        }
                    }
                }
            }
        }
        let mut results = serde_json::Map::new();
        for (index, transport) in ["prpc", "grpc"].into_iter().enumerate() {
            let s = &timings[index];
            let bytes = &traffic[index];
            let p50 = percentile(s.iter().map(|x| x.0).collect(), 50);
            let p95 = percentile(s.iter().map(|x| x.0).collect(), 95);
            let peer =
                (workload < 2).then(|| percentile(s.iter().filter_map(|x| x.1).collect(), 50));
            results.insert(
                transport.into(),
                serde_json::json!({
                    "samples": s.len(),
                    "p50Ns": p50,
                    "p95Ns": p95,
                    "peerP50Ns": peer,
                    "bytes": {
                        "up": percentile(bytes.iter().map(|x| x.0).collect(), 50),
                        "down": percentile(bytes.iter().map(|x| x.1).collect(), 50),
                        "total": percentile(bytes.iter().map(|x| x.0 + x.1).collect(), 50),
                    },
                }),
            );
        }
        report.insert(name.into(), results.into());
    }
    for session in direct.into_iter().chain(proxied) {
        session.teacher.close().await?;
        session.student.close().await?;
    }
    println!(
        "{}",
        serde_json::to_string_pretty(&serde_json::json!({
            "drawingBytes": images[0].len(), "prpcBuffered": buffered, "workloads": report,
        }))?
    );
    Ok(())
}

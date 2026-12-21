//! Runs CLI calls off the UI thread. One job at a time; each write is followed by a
//! fresh status read so the window never shows state older than the write.

use std::sync::mpsc::{Receiver, Sender, channel};

use crate::bridge::{Client, Status};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Job {
    Refresh,
    Diff {
        review: String,
        identity: String,
    },
    Freeze {
        name: String,
        agents: Vec<String>,
        borrow: Option<[String; 3]>,
    },
    Advance {
        next: String,
        after: Vec<String>,
    },
    Apply {
        review: String,
        identity: String,
    },
    Recover {
        review: String,
        identity: String,
    },
}

impl Job {
    /// What the busy indicator says.
    pub fn doing(&self) -> String {
        match self {
            Job::Advance { .. } => "Carrying drafts…".into(),
            Job::Refresh => "Reading the session…".into(),
            Job::Diff { review, .. } => format!("Loading {review}…"),
            Job::Freeze { name, .. } => format!("Freezing {name}…"),
            Job::Apply { review, .. } => format!("Applying {review}…"),
            Job::Recover { review, .. } => format!("Recovering {review}…"),
        }
    }

    /// Writes block every other control; a diff load only blocks writes that need it.
    pub fn writes(&self) -> bool {
        matches!(
            self,
            Job::Advance { .. } | Job::Freeze { .. } | Job::Apply { .. } | Job::Recover { .. }
        )
    }
}

#[derive(Debug)]
pub struct Done {
    pub job: Job,
    pub patch: Option<super::diff::Patch>,
    pub next: Option<Client>,
    /// The action's own result (`Ok("")` for a refresh).
    pub result: Result<String, String>,
    /// Status read after the job, when the job changes or reads it.
    pub status: Option<Result<Status, String>>,
}

pub struct Worker {
    tx: Sender<Done>,
    rx: Receiver<Done>,
    waker: Option<rune::Waker>,
}

impl Default for Worker {
    fn default() -> Self {
        let (tx, rx) = channel();
        Self {
            tx,
            rx,
            waker: None,
        }
    }
}

/// Performs `job` synchronously. Shared by the thread and headless snapshots.
pub fn run(client: &Client, job: &Job) -> Done {
    let mut next = None;
    let (result, reread) = match job {
        Job::Refresh => (Ok(String::new()), true),
        Job::Diff { review, identity } => (client.diff(review, identity), false),
        Job::Advance { next: dest, after } => (
            client.advance(dest, after).map(|client| {
                next = Some(client);
                String::new()
            }),
            false,
        ),
        Job::Freeze {
            name,
            agents,
            borrow,
        } => (
            client
                .freeze(name, agents, borrow.as_ref())
                .map(|()| String::new()),
            true,
        ),
        Job::Apply { review, identity } => {
            (client.apply(review, identity).map(|()| String::new()), true)
        }
        Job::Recover { review, identity } => (
            client.recover(review, identity).map(|()| String::new()),
            true,
        ),
    };
    let status = reread.then(|| client.status());
    Done {
        next,
        patch: result
            .as_ref()
            .ok()
            .filter(|_| matches!(job, Job::Diff { .. }))
            .map(|raw| super::diff::parse(raw)),
        job: job.clone(),
        result,
        status,
    }
}

impl Worker {
    pub fn set_waker(&mut self, waker: rune::Waker) {
        self.waker = Some(waker);
    }

    pub fn start(&self, client: &Client, job: Job) {
        let client = client.clone();
        let tx = self.tx.clone();
        let waker = self.waker.clone();
        let failed_job = job.clone();
        let spawned = std::thread::Builder::new()
            .name("litze-job".into())
            .spawn(move || {
                let done = run(&client, &job);
                let _ = tx.send(done);
                if let Some(w) = waker {
                    w();
                }
            });
        if let Err(e) = spawned {
            let _ = self.tx.send(Done {
                job: failed_job,
                patch: None,
                next: None,
                result: Err(format!("Cannot start a worker: {e}")),
                status: Some(Err(e.to_string())),
            });
            if let Some(w) = &self.waker {
                w();
            }
        }
    }

    pub fn take(&self) -> Option<Done> {
        self.rx.try_recv().ok()
    }
}

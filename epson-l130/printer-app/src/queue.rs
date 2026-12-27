//! The print jobs. Jobs that came in wait as files in the job folder, so they
//! are still there after a power cut. The file is deleted when its printing
//! starts: a job that was half printed is not printed again.

use crate::gutenprint::{self, Settings};
use crate::raster::Raster;
use crate::usb::{self, State as Port, Usb};
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, SyncSender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const MAX_WAITING: usize = 50;
const MAX_FINISHED: usize = 50;
/// All waiting files together.
const MAX_BYTES: u64 = 2 << 30;
/// A job without its document is given up after this.
const DOCUMENT_TIMEOUT: Duration = Duration::from_secs(300);
/// After a cancel: how long the printer may take no data before we give up.
const CANCEL_TIMEOUT: Duration = Duration::from_secs(10);

/// The numbers are IPP's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum JobState {
    /// Made with Create-Job: the document has not come yet.
    Incoming = 4,
    Pending = 3,
    Printing = 5,
    Canceled = 7,
    Aborted = 8,
    Completed = 9,
}

impl JobState {
    pub fn finished(self) -> bool {
        self as i32 >= 7
    }
}

/// When something happened: seconds since the program started, and the date.
#[derive(Clone, Copy, Debug)]
pub struct When {
    pub up: i32,
    pub date: u64,
}

#[derive(Clone, Debug)]
pub enum Work {
    Pages { settings: Settings, copies: u32 },
    /// The document is bytes for the printer (nozzle check, head cleaning).
    Raw,
}

#[derive(Clone, Debug)]
pub struct Job {
    pub id: i32,
    pub name: String,
    pub user: String,
    pub work: Work,
    pub state: JobState,
    pub message: String,
    pub pages: i32,
    pub bytes: u64,
    pub created: When,
    pub started: Option<When>,
    pub ended: Option<When>,
    cancel: Arc<AtomicBool>,
    receiving: bool,
}

impl Job {
    pub fn canceling(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }
}

/// What the printer is doing, for people to read.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Printer {
    Fine,
    Offline,
    NoPaper,
    Error,
}

struct Inner {
    jobs: VecDeque<Job>,
    last_id: i32,
    printer: Printer,
    changed: When,
}

/// Where the printer's commands go.
#[derive(Clone)]
pub enum Target {
    Usb,
    /// A folder, for tests: one file per job.
    Folder(PathBuf),
}

pub struct Queue {
    dir: PathBuf,
    target: Target,
    start: Instant,
    inner: Mutex<Inner>,
    wake: Condvar,
}

pub enum Refused {
    Busy,
    TooLarge,
    /// Not one of the two page image formats.
    Format,
    Failed(io::Error),
}

impl Queue {
    pub fn open(dir: PathBuf, target: Target) -> io::Result<Arc<Queue>> {
        fs::create_dir_all(&dir)?;
        let last_id = fs::read_to_string(dir.join("last-id"))
            .ok()
            .and_then(|t| t.trim().parse().ok())
            .unwrap_or(0);
        let start = Instant::now();
        let now = When { up: 1, date: today() };
        let mut jobs = Vec::new();
        for f in fs::read_dir(&dir)?.flatten() {
            let name = f.file_name().to_string_lossy().into_owned();
            if name == "last-id" {
                continue;
            }
            match name.parse().ok().and_then(|id| load(id, f.path(), now).ok()) {
                Some(job) => jobs.push(job),
                // Never came in completely, or can't be read.
                None => fs::remove_file(f.path())?,
            }
        }
        jobs.sort_by_key(|j| j.id);
        let last_id = jobs.last().map_or(0, |j| j.id).max(last_id);
        let inner = Inner { jobs: jobs.into(), last_id, printer: Printer::Fine, changed: now };
        let queue = Arc::new(Queue {
            dir,
            target,
            start,
            inner: Mutex::new(inner),
            wake: Condvar::new(),
        });
        let worker = queue.clone();
        std::thread::Builder::new().name("print".into()).spawn(move || worker.run())?;
        Ok(queue)
    }

    pub fn now(&self) -> When {
        When { up: self.start.elapsed().as_secs() as i32 + 1, date: today() }
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn part(&self, id: i32) -> PathBuf {
        self.dir.join(format!("{id}.part"))
    }
    fn file(&self, id: i32) -> PathBuf {
        self.dir.join(id.to_string())
    }

    /// A new job that waits for its document.
    pub fn create(&self, name: &str, user: &str, work: Work) -> Result<Job, Refused> {
        let now = self.now();
        let mut q = self.lock();
        if q.jobs.iter().filter(|j| !j.state.finished()).count() >= MAX_WAITING {
            return Err(Refused::Busy);
        }
        // Not used again after a restart: a Mac asks for its job by number.
        let id = q.last_id.checked_add(1).unwrap_or(1);
        fs::write(self.dir.join("last-id"), id.to_string()).map_err(Refused::Failed)?;
        q.last_id = id;
        let job = Job {
            id,
            name: short(name),
            user: short(user),
            work,
            state: JobState::Incoming,
            message: String::new(),
            pages: 0,
            bytes: 0,
            created: now,
            started: None,
            ended: None,
            cancel: Arc::default(),
            receiving: false,
        };
        q.jobs.push_back(job.clone());
        while q.jobs.iter().filter(|j| j.state.finished()).count() > MAX_FINISHED {
            let first = q.jobs.iter().position(|j| j.state.finished()).unwrap_or(0);
            q.jobs.remove(first);
        }
        Ok(job)
    }

    /// Takes the document of a job and puts the job in the queue.
    pub fn receive(&self, id: i32, document: &mut dyn Read) -> Result<(), Refused> {
        let gone = || Refused::Failed(io::Error::other("the job is not waiting for a document"));
        let (job, cancel) = {
            let mut q = self.lock();
            let j = q.jobs.iter_mut().find(|j| j.id == id).ok_or_else(gone)?;
            if j.state != JobState::Incoming || j.receiving {
                return Err(gone());
            }
            j.receiving = true;
            (j.clone(), j.cancel.clone())
        };
        let result = self.store(&job, &cancel, document);
        let mut q = self.lock();
        let used: u64 = q.jobs.iter().filter(|j| j.id != id).map(|j| j.bytes).sum();
        let now = self.now();
        let Some(j) = q.jobs.iter_mut().find(|j| j.id == id) else { return Err(gone()) };
        j.receiving = false;
        let result = match result {
            _ if cancel.load(Ordering::SeqCst) => {
                j.end(JobState::Canceled, "canceled", now);
                Ok(())
            }
            Ok(n) if used + n > MAX_BYTES => Err(Refused::TooLarge),
            Ok(n) => fs::rename(self.part(id), self.file(id)).map_err(Refused::Failed).map(|()| {
                j.bytes = n;
                j.state = JobState::Pending;
            }),
            Err(e) => Err(e),
        };
        match result {
            Ok(()) => {}
            Err(Refused::Format) => j.end(JobState::Aborted, "wrong document format", now),
            Err(_) => j.end(JobState::Aborted, "the document did not arrive", now),
        }
        if j.state != JobState::Pending {
            let _ = fs::remove_file(self.part(id));
        }
        self.wake.notify_all();
        result
    }

    fn store(&self, job: &Job, cancel: &AtomicBool, from: &mut dyn Read) -> Result<u64, Refused> {
        let failed = Refused::Failed;
        let mut f = File::create(self.part(job.id)).map_err(failed)?;
        f.write_all(header(job).as_bytes()).map_err(Refused::Failed)?;
        let mut from = from;
        let mut first = Vec::new();
        if let Work::Pages { .. } = job.work {
            // Whatever the client calls it.
            (&mut from).take(8).read_to_end(&mut first).map_err(Refused::Failed)?;
            if first != b"UNIRAST\0" && first != b"RaS2PwgR" {
                return Err(Refused::Format);
            }
            f.write_all(&first).map_err(Refused::Failed)?;
        }
        let mut buf = vec![0; 64 * 1024];
        let mut total = first.len() as u64;
        loop {
            let n = from.read(&mut buf).map_err(Refused::Failed)?;
            if n == 0 || cancel.load(Ordering::SeqCst) {
                break;
            }
            total += n as u64;
            if total > MAX_BYTES {
                return Err(Refused::TooLarge);
            }
            f.write_all(&buf[..n]).map_err(Refused::Failed)?;
        }
        Ok(total)
    }

    pub fn jobs(&self) -> Vec<Job> {
        self.lock().jobs.iter().cloned().collect()
    }
    pub fn job(&self, id: i32) -> Option<Job> {
        self.lock().jobs.iter().find(|j| j.id == id).cloned()
    }

    /// The printer now, and since when.
    pub fn printer(&self) -> (Printer, When) {
        let busy = self.lock().jobs.iter().any(|j| j.state == JobState::Printing);
        // While printing, the print thread knows it.
        if !busy {
            if let Target::Usb = self.target {
                self.set_printer(if usb::find().is_some() { Printer::Fine } else { Printer::Offline });
            }
        }
        let q = self.lock();
        (q.printer, q.changed)
    }

    fn set_printer(&self, p: Printer) {
        let now = self.now();
        let mut q = self.lock();
        if q.printer != p {
            crate::log!("printer: {p:?}");
            q.printer = p;
            q.changed = now;
        }
    }

    /// False when the job is already finished.
    pub fn cancel(&self, id: i32) -> bool {
        let now = self.now();
        let mut q = self.lock();
        let Some(j) = q.jobs.iter_mut().find(|j| j.id == id && !j.state.finished()) else {
            return false;
        };
        j.cancel.store(true, Ordering::SeqCst);
        if j.state != JobState::Printing && !j.receiving {
            j.end(JobState::Canceled, "canceled", now);
            let _ = fs::remove_file(self.file(id));
        }
        q.changed = now;
        self.wake.notify_all();
        true
    }

    /// The print thread: one job after the other.
    fn run(self: Arc<Self>) {
        loop {
            let id = self.next();
            // The job stays in the queue until the printer is there.
            let path = match &self.target {
                Target::Folder(_) => None,
                Target::Usb => match usb::find() {
                    Some(p) => Some(p),
                    None => {
                        self.set_printer(Printer::Offline);
                        std::thread::sleep(Duration::from_secs(2));
                        continue;
                    }
                },
            };
            let out = match self.open_target(id, path) {
                Ok(o) => o,
                Err(e) => {
                    crate::log!("can't open the printer: {e}");
                    self.set_printer(Printer::Error);
                    std::thread::sleep(Duration::from_secs(5));
                    continue;
                }
            };
            self.set_printer(Printer::Fine);
            let now = self.now();
            let Some(job) = self.edit(id, |j| {
                if j.state == JobState::Pending {
                    j.state = JobState::Printing;
                    j.started = Some(now);
                }
            }) else {
                continue;
            };
            if job.state != JobState::Printing {
                continue; // Canceled just now.
            }
            crate::log!("job {id}: printing");
            let result = self.print(&job, out);
            let now = self.now();
            self.edit(id, |j| {
                match &result {
                    _ if j.canceling() => j.end(JobState::Canceled, "canceled", now),
                    Ok(()) => j.end(JobState::Completed, "", now),
                    Err(e) => j.end(JobState::Aborted, &e.to_string(), now),
                }
                crate::log!("job {id}: {:?} {}", j.state, j.message);
            });
            self.set_printer(Printer::Fine);
        }
    }

    /// Waits for a job that can be printed.
    fn next(&self) -> i32 {
        let mut q = self.lock();
        loop {
            let now = self.now();
            for j in &mut q.jobs {
                let age = Duration::from_secs((now.up - j.created.up).max(0) as u64);
                if j.state == JobState::Incoming && !j.receiving && age > DOCUMENT_TIMEOUT {
                    j.end(JobState::Aborted, "the document did not arrive", now);
                }
            }
            if let Some(j) = q.jobs.iter().find(|j| j.state == JobState::Pending) {
                return j.id;
            }
            q = self.wake.wait_timeout(q, Duration::from_secs(60)).unwrap_or_else(|e| e.into_inner()).0;
        }
    }

    fn edit(&self, id: i32, change: impl FnOnce(&mut Job)) -> Option<Job> {
        let mut q = self.lock();
        let j = q.jobs.iter_mut().find(|j| j.id == id)?;
        change(j);
        Some(j.clone())
    }

    fn open_target(
        self: &Arc<Self>,
        id: i32,
        path: Option<PathBuf>,
    ) -> io::Result<Box<dyn Write + Send>> {
        let path = match (&self.target, path) {
            (Target::Folder(dir), _) => {
                return Ok(Box::new(File::create(dir.join(format!("{id}.prn")))?))
            }
            (_, Some(p)) => p,
            (_, None) => return Err(io::Error::other("the printer is not on USB")),
        };
        let cancel = self.job(id).map(|j| j.cancel).unwrap_or_default();
        let queue = self.clone();
        let waiting = move |state, waited| {
            queue.set_printer(match state {
                Port::Fine => Printer::Fine,
                Port::NoPaper => Printer::NoPaper,
                Port::Error => Printer::Error,
            });
            cancel.load(Ordering::SeqCst) && waited > CANCEL_TIMEOUT
        };
        Ok(Box::new(Usb::open(&path, Box::new(waiting))?))
    }

    /// Makes the printer's commands here and sends them in a second thread, so
    /// the print head doesn't wait for the next part of the page.
    fn print(&self, job: &Job, mut out: Box<dyn Write + Send>) -> io::Result<()> {
        let mut file = File::open(self.file(job.id))?;
        fs::remove_file(self.file(job.id))?;
        let start = BufReader::new(&file).read_until(b'\n', &mut Vec::new())? as u64;
        std::thread::scope(|s| {
            let (send, blocks) = sync_channel::<Vec<u8>>(16);
            let sender = s.spawn(move || -> io::Result<()> {
                for b in blocks {
                    out.write_all(&b)?;
                }
                out.flush()
            });
            let made = self.make(job, &mut file, start, Blocks(send));
            // An error of the printer is the reason for the other one.
            match sender.join() {
                Ok(sent) => sent.and(made),
                Err(_) => Err(io::Error::other("sending failed")),
            }
        })
    }

    fn make(&self, job: &Job, file: &mut File, start: u64, out: Blocks) -> io::Result<()> {
        let mut out = BufWriter::with_capacity(32 * 1024, out);
        match &job.work {
            Work::Raw => {
                file.seek(SeekFrom::Start(start))?;
                io::copy(file, &mut out)?;
            }
            Work::Pages { settings, copies } => {
                let mut pages = 0;
                for _ in 0..*copies {
                    file.seek(SeekFrom::Start(start))?;
                    let input = Stoppable { file: &mut *file, cancel: &job.cancel };
                    let mut raster = Raster::open(BufReader::with_capacity(64 * 1024, input))?;
                    let n = gutenprint::print(&mut raster, settings, &mut out, &mut |_| {
                        pages += 1;
                        self.edit(job.id, |j| j.pages = pages);
                    })?;
                    if n == 0 {
                        return Err(io::Error::other("the document has no pages"));
                    }
                }
            }
        }
        out.flush()
    }
}

/// When a job is canceled, its document "breaks off" here: Gutenprint then
/// ends the page and the job, and the printer lets go of the paper.
struct Stoppable<'a> {
    file: &'a mut File,
    cancel: &'a AtomicBool,
}

impl Read for Stoppable<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.cancel.load(Ordering::SeqCst) {
            return Err(io::Error::other("canceled"));
        }
        self.file.read(buf)
    }
}

struct Blocks(SyncSender<Vec<u8>>);

impl Write for Blocks {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.send(b.to_vec()).map_err(|_| io::Error::other("the printer is gone"))?;
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Job {
    fn end(&mut self, state: JobState, message: &str, now: When) {
        self.state = state;
        self.message = message.into();
        self.ended = Some(now);
        self.bytes = 0;
    }
}

/// Names from outside: not too long, and no line ends or tabs.
fn short(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).take(200).collect()
}

/// The first line of a job file: what is needed to print it after a restart.
fn header(job: &Job) -> String {
    let work = match &job.work {
        Work::Raw => "raw\t\t\t\t".into(),
        Work::Pages { settings: s, copies } => {
            let color = if s.gray { "gray" } else { "color" };
            format!("{copies}\t{}\t{}\t{}\t{color}", s.quality, s.media, s.image)
        }
    };
    format!("{work}\t{}\t{}\n", job.user, job.name)
}

fn load(id: i32, path: PathBuf, now: When) -> io::Result<Job> {
    let bad = || io::Error::other("not a job file");
    let mut line = Vec::new();
    let file = File::open(path)?;
    let size = file.metadata()?.len();
    let start = BufReader::new(file).take(4096).read_until(b'\n', &mut line)? as u64;
    let line = String::from_utf8(line).map_err(|_| bad())?;
    let fields: Vec<&str> = line.trim_end_matches('\n').split('\t').collect();
    let [copies, quality, media, image, color, user, name] = fields[..] else { return Err(bad()) };
    let work = match copies {
        "raw" => Work::Raw,
        n => Work::Pages {
            settings: Settings {
                quality: quality.into(),
                media: media.into(),
                image: image.into(),
                gray: color == "gray",
            },
            copies: n.parse().map_err(|_| bad())?,
        },
    };
    Ok(Job {
        id,
        name: name.into(),
        user: user.into(),
        work,
        state: JobState::Pending,
        message: String::new(),
        pages: 0,
        bytes: size - start,
        created: now,
        started: None,
        ended: None,
        cancel: Arc::default(),
        receiving: false,
    })
}

fn today() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

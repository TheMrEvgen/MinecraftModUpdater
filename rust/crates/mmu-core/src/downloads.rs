//! Учёт загрузок для страницы «Загрузки» (перенос `downloads.py`).
//!
//! Загрузка ([`Job`]) — одна операция: обновление модов, установка из каталога, установка или обновление сборки.
//! Потоки, которые качают, сообщают о каждом файле (`file_started` / `file_bytes` / `file_done`); окно несколько
//! раз в секунду вызывает `sample` и само показывает скорость и оставшееся время. Все методы потокобезопасны.
//!
//! Код скачивания находит свою загрузку через [`current`]: поток операции включает её на время работы
//! ([`with_job`]) и передаёт параллельным потокам явно — так учёт не нужно протаскивать через все слои.
//!
//! Управление: `pause`/`resume` — потоки ждут в `wait_if_paused` (и докачивают файл с того же места);
//! `cancel`; повтор — снова скачать файлы с ошибкой (окно знает, как повторить операцию). Загрузка в очереди
//! (`Waiting`) ещё не началась — она начнётся, когда закончатся те, что выше.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};



/// Скорость — по последним секундам: видно, если загрузка встала
const SPEED_WINDOW: f64 = 4.0;
/// Сколько секунд держим для графика скорости
pub const HISTORY_SECONDS: usize = 90;
/// Завершённых загрузок в списке
const KEEP_FINISHED: usize = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Queued,
    Active,
    Done,
    Failed,
    Cancelled,
    /// Вся загрузка ждёт своей очереди
    Waiting,
}

#[derive(Debug, Clone, PartialEq)]
pub struct File {
    pub key: String,
    pub name: String,
    pub size: u64,
    pub done: u64,
    pub state: State,
    pub error: String,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Totals {
    pub bytes: u64,
    pub size: u64,
    pub files: usize,
    pub files_done: usize,
    pub failed: usize,
    pub active: usize,
}

struct Inner {
    files: Vec<File>,
    state: State,
    finished: Option<f64>,
    summary: String,
    samples: VecDeque<(f64, u64)>,
    history: Vec<f64>,
    last_second: u64,
}

pub struct Job {
    pub id: u64,
    pub title: String,
    /// mods — моды сборки, modpack — готовая сборка
    pub kind: &'static str,
    cancel: Arc<AtomicBool>,
    paused: AtomicBool,
    /// Окно умеет повторить операцию (докачать файлы с ошибкой)
    retryable: AtomicBool,
    inner: Mutex<Inner>,
}

fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn clock() -> f64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_secs_f64()
}

impl Job {
    fn new(id: u64, title: &str, kind: &'static str, cancel: Arc<AtomicBool>) -> Self {
        Self {
            id,
            title: title.to_string(),
            kind,
            cancel,
            paused: AtomicBool::new(false),
            retryable: AtomicBool::new(false),
            inner: Mutex::new(Inner {
                files: Vec::new(),
                state: State::Active,
                finished: None,
                summary: String::new(),
                samples: VecDeque::new(),
                history: Vec::new(),
                last_second: 0,
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn with_file(&self, key: &str, f: impl FnOnce(&mut File)) {
        if let Some(file) = self.lock().files.iter_mut().find(|x| x.key == key) {
            f(file);
        }
    }

    // --- Сообщения от потоков, которые качают ---

    pub fn add_file(&self, key: &str, name: &str, size: u64) {
        let mut inner = self.lock();
        inner.files.retain(|f| f.key != key);
        inner.files.push(File { key: key.into(), name: name.into(), size, done: 0, state: State::Queued, error: String::new() });
    }

    pub fn file_started(&self, key: &str) {
        self.with_file(key, |f| f.state = State::Active);
    }

    /// Скачано `done` из `total` (0 — размер неизвестен).
    pub fn file_progress(&self, key: &str, done: u64, total: u64) {
        self.with_file(key, |f| {
            f.state = State::Active;
            f.done = done;
            if total > 0 {
                f.size = total;
            }
        });
    }

    /// Ещё `n` байт файла.
    pub fn file_bytes(&self, key: &str, n: u64) {
        self.with_file(key, |f| {
            f.state = State::Active;
            f.done += n;
        });
    }

    /// Файл начат заново (сервер не умеет докачку).
    pub fn file_reset(&self, key: &str) {
        self.with_file(key, |f| f.done = 0);
    }

    pub fn file_done(&self, key: &str, error: Option<&str>, cancelled: bool) {
        self.with_file(key, |f| {
            f.state = if cancelled {
                State::Cancelled
            } else if error.is_some() {
                State::Failed
            } else {
                State::Done
            };
            f.error = error.unwrap_or_default().to_string();
            if f.state == State::Done {
                f.done = f.done.max(f.size);
            }
        });
    }

    pub fn finish(&self, state: State, summary: &str) {
        let mut inner = self.lock();
        if inner.finished.is_some() {
            return;
        }
        inner.state = state;
        inner.summary = summary.to_string();
        inner.finished = Some(unix_now());
        for f in inner.files.iter_mut().filter(|f| matches!(f.state, State::Queued | State::Active)) {
            if state == State::Cancelled {
                f.state = State::Cancelled;
            }
        }
    }

    pub fn cancel(&self) {
        if !self.is_finished() {
            self.paused.store(false, Ordering::Relaxed); // Поток на паузе должен проснуться, чтобы увидеть отмену
            self.cancel.store(true, Ordering::Relaxed);
        }
    }

    pub fn cancelled(&self) -> &AtomicBool {
        &self.cancel
    }

    // --- Пауза ---

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    pub fn pause(&self) {
        if !self.is_finished() {
            self.paused.store(true, Ordering::Relaxed);
        }
    }

    pub fn resume(&self) {
        self.paused.store(false, Ordering::Relaxed);
    }

    /// Для качающих потоков: ждёт, пока сняли с паузы. true — пауза была (соединение стоит открыть заново).
    pub fn wait_if_paused(&self) -> bool {
        let was = self.is_paused();
        while self.is_paused() && !self.cancel.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(200));
        }
        was
    }

    // --- Очередь и повтор ---

    pub fn wait_in_queue(&self) {
        self.lock().state = State::Waiting;
    }

    pub fn start_now(&self) {
        let mut inner = self.lock();
        if inner.state == State::Waiting {
            inner.state = State::Active;
        }
    }

    pub fn set_retryable(&self, value: bool) {
        self.retryable.store(value, Ordering::Relaxed);
    }

    pub fn can_retry(&self) -> bool {
        let inner = self.lock();
        self.retryable.load(Ordering::Relaxed)
            && inner.finished.is_some()
            && inner.files.iter().any(|f| matches!(f.state, State::Failed | State::Cancelled))
    }

    /// Повтор: файлы `keys` снова в очереди, загрузка снова идёт.
    pub fn restart(&self, keys: &[String]) {
        let mut inner = self.lock();
        for f in inner.files.iter_mut().filter(|f| keys.contains(&f.key)) {
            f.state = State::Queued;
            f.error.clear();
            f.done = 0;
        }
        inner.state = State::Active;
        inner.finished = None;
        inner.summary.clear();
        inner.samples.clear();
        drop(inner);
        self.cancel.store(false, Ordering::Relaxed);
        self.resume();
    }

    pub fn failed_keys(&self) -> Vec<String> {
        self.lock().files.iter().filter(|f| matches!(f.state, State::Failed | State::Cancelled)).map(|f| f.key.clone()).collect()
    }

    // --- Чтение для окна ---

    pub fn state(&self) -> State {
        self.lock().state
    }

    pub fn is_finished(&self) -> bool {
        self.lock().finished.is_some()
    }

    /// Когда закончилась (Unix-время)
    pub fn finished_at(&self) -> Option<f64> {
        self.lock().finished
    }

    pub fn summary(&self) -> String {
        self.lock().summary.clone()
    }

    pub fn history(&self) -> Vec<f64> {
        self.lock().history.clone()
    }

    pub fn totals(&self) -> Totals {
        totals_of(&self.lock().files)
    }

    /// Запоминает, сколько скачано к этому моменту (окно вызывает несколько раз в секунду).
    pub fn sample(&self) {
        self.sample_at(clock());
    }

    fn sample_at(&self, now: f64) {
        let speed_paused = self.is_paused();
        let mut inner = self.lock();
        let done = totals_of(&inner.files).bytes;
        inner.samples.push_back((now, done));
        while inner.samples.len() > 2 && now - inner.samples[0].0 > SPEED_WINDOW {
            inner.samples.pop_front();
        }
        let second = now as u64;
        if second != inner.last_second && inner.finished.is_none() {
            inner.last_second = second;
            let speed = speed_of(&inner, speed_paused);
            inner.history.push(speed);
            let extra = inner.history.len().saturating_sub(HISTORY_SECONDS);
            inner.history.drain(..extra);
        }
    }

    /// Байт в секунду за последние секунды.
    pub fn speed(&self) -> f64 {
        let paused = self.is_paused();
        speed_of(&self.lock(), paused)
    }

    /// Сколько секунд осталось; None — пока не понять (скорость ноль или размер неизвестен).
    pub fn eta(&self) -> Option<f64> {
        let totals = self.totals();
        let speed = self.speed();
        if self.is_finished() || speed <= 0.0 || totals.size == 0 {
            return None;
        }
        Some((totals.size.saturating_sub(totals.bytes)) as f64 / speed)
    }

    pub fn fraction(&self) -> f32 {
        let t = self.totals();
        if t.size > 0 {
            (t.bytes as f64 / t.size as f64).min(1.0) as f32
        } else if t.files > 0 {
            t.files_done as f32 / t.files as f32
        } else {
            0.0
        }
    }

    /// Файлы для списка: сначала те, что качаются, потом ошибки, очередь и готовые.
    pub fn files(&self) -> Vec<File> {
        let order = |s: State| match s {
            State::Active => 0,
            State::Failed => 1,
            State::Queued | State::Waiting => 2,
            State::Cancelled => 3,
            State::Done => 4,
        };
        let mut files = self.lock().files.clone();
        files.sort_by_key(|f| order(f.state));
        files
    }

    /// Особое состояние вместо времени: на паузе или ждёт очереди.
    pub fn status_text(&self) -> Option<&'static str> {
        if self.state() == State::Waiting {
            Some(tr!("ждёт очереди"))
        } else if self.is_paused() && !self.is_finished() {
            Some(tr!("на паузе"))
        } else {
            None
        }
    }
}

fn totals_of(files: &[File]) -> Totals {
    Totals {
        bytes: files.iter().map(|f| f.done).sum(),
        size: files.iter().map(|f| f.size.max(f.done)).sum(),
        files: files.len(),
        files_done: files.iter().filter(|f| f.state == State::Done).count(),
        failed: files.iter().filter(|f| f.state == State::Failed).count(),
        active: files.iter().filter(|f| f.state == State::Active).count(),
    }
}

fn speed_of(inner: &Inner, paused: bool) -> f64 {
    if inner.samples.len() < 2 || inner.finished.is_some() || paused || inner.state == State::Waiting {
        return 0.0;
    }
    let (start, first) = inner.samples[0];
    let (end, last) = inner.samples[inner.samples.len() - 1];
    if end > start {
        last.saturating_sub(first) as f64 / (end - start)
    } else {
        0.0
    }
}

pub fn format_eta(seconds: Option<f64>) -> String {
    match seconds {
        None => tr!("оцениваем…").into(),
        Some(s) if s < 60.0 => tr!("меньше минуты").into(),
        Some(s) => {
            let minutes = (s / 60.0).round() as u64;
            if minutes < 60 {
                tr!("~{0} мин", minutes)
            } else {
                tr!("~{0} ч {1} мин", minutes / 60, minutes % 60)
            }
        }
    }
}

// ---------------------------------------------------------------------- Список загрузок

#[derive(Default)]
pub struct Manager {
    jobs: Mutex<Vec<Arc<Job>>>,
    next: AtomicU64,
}

impl Manager {
    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Arc<Job>>> {
        self.jobs.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Новая загрузка в конце очереди; старые завершённые сверх [`KEEP_FINISHED`] уходят из списка.
    pub fn start(&self, title: &str, kind: &'static str, cancel: Arc<AtomicBool>) -> Arc<Job> {
        let job = Arc::new(Job::new(self.next.fetch_add(1, Ordering::Relaxed) + 1, title, kind, cancel));
        let mut jobs = self.lock();
        jobs.push(job.clone());
        let mut finished: Vec<(f64, u64)> = jobs.iter().filter_map(|j| j.finished_at().map(|t| (t, j.id))).collect();
        finished.sort_by(|a, b| b.0.total_cmp(&a.0));
        let old: Vec<u64> = finished.iter().skip(KEEP_FINISHED).map(|(_, id)| *id).collect();
        jobs.retain(|j| !old.contains(&j.id));
        job
    }

    pub fn get(&self, id: u64) -> Option<Arc<Job>> {
        self.lock().iter().find(|j| j.id == id).cloned()
    }

    /// Сдвиг среди ждущих: -1 — начнётся раньше, +1 — позже.
    pub fn move_job(&self, id: u64, delta: i32) {
        let mut jobs = self.lock();
        let waiting: Vec<usize> = jobs.iter().enumerate().filter(|(_, j)| j.state() == State::Waiting).map(|(i, _)| i).collect();
        let Some(pos) = waiting.iter().position(|&i| jobs[i].id == id) else { return };
        let other = (pos as i32 + delta).clamp(0, waiting.len() as i32 - 1) as usize;
        jobs.swap(waiting[pos], waiting[other]);
    }

    /// Первая незавершённая загрузка этого вида — её очередь качать.
    pub fn is_turn(&self, id: u64, kind: &str) -> bool {
        self.lock().iter().find(|j| j.kind == kind && !j.is_finished()).is_none_or(|j| j.id == id)
    }

    /// Порядок в очереди (меньше — раньше); завершённые и чужие — в конце.
    pub fn position(&self, id: u64) -> usize {
        self.lock().iter().position(|j| j.id == id && !j.is_finished()).unwrap_or(usize::MAX)
    }

    pub fn active(&self) -> Vec<Arc<Job>> {
        self.lock().iter().filter(|j| !j.is_finished()).cloned().collect()
    }

    /// Для показа: идущие и ждущие — в порядке очереди, затем завершённые, свежие сверху.
    pub fn all(&self) -> Vec<Arc<Job>> {
        let jobs = self.lock().clone();
        let mut running: Vec<Arc<Job>> = jobs.iter().filter(|j| !j.is_finished()).cloned().collect();
        let mut done: Vec<Arc<Job>> = jobs.into_iter().filter(|j| j.is_finished()).collect();
        done.sort_by(|a, b| b.finished_at().unwrap_or(0.0).total_cmp(&a.finished_at().unwrap_or(0.0)));
        running.extend(done);
        running
    }

    pub fn clear_finished(&self) {
        self.lock().retain(|j| !j.is_finished());
    }
}

/// Общий список загрузок программы.
pub fn manager() -> &'static Manager {
    static MANAGER: OnceLock<Manager> = OnceLock::new();
    MANAGER.get_or_init(Manager::default)
}

thread_local! {
    static CURRENT: RefCell<Option<Arc<Job>>> = const { RefCell::new(None) };
}

/// Выполняет `f` с загрузкой `job` как текущей для этого потока (её найдёт код скачивания).
pub fn with_job<R>(job: Option<Arc<Job>>, f: impl FnOnce() -> R) -> R {
    let previous = CURRENT.with(|c| c.replace(job));
    let result = f();
    CURRENT.with(|c| *c.borrow_mut() = previous);
    result
}

/// Загрузка, которую ведёт этот поток (если есть).
pub fn current() -> Option<Arc<Job>> {
    CURRENT.with(|c| c.borrow().clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job() -> Job {
        Job::new(1, "t", "mods", Arc::new(AtomicBool::new(false)))
    }

    #[test]
    fn totals_speed_and_eta() {
        let j = job();
        j.add_file("a", "A", 1000);
        j.add_file("b", "B", 1000);
        j.sample_at(0.0);
        j.file_bytes("a", 500);
        j.sample_at(1.0);
        assert_eq!(j.speed(), 500.0);
        assert_eq!(j.eta(), Some(3.0));
        j.file_done("a", None, false);
        j.file_done("b", Some("нет сети"), false);
        let t = j.totals();
        assert_eq!((t.files_done, t.failed, t.bytes), (1, 1, 1000));
        assert_eq!(j.files()[0].key, "b", "ошибки выше готовых");
        j.set_retryable(true);
        assert!(!j.can_retry(), "пока идёт — повторять нечего");
        j.finish(State::Failed, "");
        assert!(j.can_retry());
        j.restart(&j.failed_keys());
        assert!(!j.is_finished());
        assert_eq!(j.files().iter().find(|f| f.key == "b").map(|f| f.state), Some(State::Queued));
    }

    #[test]
    fn pause_stops_speed() {
        let j = job();
        j.add_file("a", "A", 1000);
        j.sample_at(0.0);
        j.file_bytes("a", 100);
        j.sample_at(1.0);
        j.pause();
        assert_eq!(j.speed(), 0.0);
        assert_eq!(j.status_text(), Some("на паузе"));
        j.resume();
        assert!(!j.wait_if_paused());
    }

    #[test]
    fn queue_order_and_move() {
        let m = Manager::default();
        let flag = || Arc::new(AtomicBool::new(false));
        let a = m.start("a", "modpack", flag());
        let b = m.start("b", "modpack", flag());
        let c = m.start("c", "modpack", flag());
        b.wait_in_queue();
        c.wait_in_queue();
        assert!(m.is_turn(a.id, "modpack"));
        assert!(!m.is_turn(c.id, "modpack"));
        m.move_job(c.id, -1);
        assert!(m.position(c.id) < m.position(b.id));
        a.finish(State::Done, "");
        assert!(m.is_turn(c.id, "modpack"));
        assert_eq!(m.all().last().map(|j| j.id), Some(a.id), "завершённые — в конце");
        m.clear_finished();
        assert!(m.get(a.id).is_none());
    }

    #[test]
    fn current_job_is_per_thread() {
        let j = Arc::new(job());
        assert!(current().is_none());
        with_job(Some(j.clone()), || {
            assert_eq!(current().map(|c| c.id), Some(1));
            std::thread::spawn(|| assert!(current().is_none())).join().unwrap();
        });
        assert!(current().is_none());
        assert_eq!(format_eta(Some(30.0)), "меньше минуты");
        assert_eq!(format_eta(Some(3900.0)), "~1 ч 5 мин");
    }
}

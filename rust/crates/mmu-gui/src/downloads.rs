//! Страница «Загрузки» и индикатор в боковой панели. Учёт — `mmu_core::downloads::manager()`; окно несколько
//! раз в секунду обновляет страницу, пока что-то качается.

use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use mmu_core::downloads::{self, format_eta, Job, State};
use mmu_core::install::Outcome;
use mmu_core::tr;
use mmu_core::view::format_size;
use slint::{ModelRc, VecModel};

use crate::app::{ui_of, with_app, App};
use crate::{DlFile, DlJob};

const TICK: Duration = Duration::from_millis(250);
/// Сколько секунд после завершения ещё обновлять страницу (чтобы показать «Готово»)
const DONE_VISIBLE_SECONDS: f64 = 20.0;
/// Номер страницы «Загрузки»
pub const PAGE: i32 = 6;

#[derive(Default)]
pub struct DownloadsState {
    timer: slint::Timer,
    selected: Option<u64>,
    /// Пользователь сам выбрал загрузку в списке
    picked: bool,
}

fn now() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Строка состояния: «12 МБ из 40 МБ · 3 МБ/с · осталось ~1 мин» или итог.
pub fn status_line(job: &Job) -> String {
    let t = job.totals();
    if job.is_finished() {
        let summary = job.summary();
        if !summary.is_empty() {
            return summary;
        }
        return match job.state() {
            State::Done => tr!("Готово"),
            State::Cancelled => tr!("Отменено"),
            _ => tr!("С ошибками"),
        }
        .into();
    }
    let size = if t.size > 0 { format_size(t.size) } else { "?".into() };
    match job.status_text() {
        Some(special) => tr!("{0} из {1} · {2}", format_size(t.bytes), size, special),
        None => tr!("{0} из {1} · {2}/с · осталось {3}", format_size(t.bytes), size, format_size(job.speed() as u64), format_eta(job.eta())),
    }
}

/// Итог загрузки модов по результатам установки.
pub fn finish_outcomes(job: &Job, outcomes: &[Outcome], cancelled: bool) {
    let ok = outcomes.iter().filter(|o| o.is_ok()).count();
    let failed = outcomes.len() - ok;
    if cancelled {
        job.finish(State::Cancelled, &tr!("Отменено · готово {0}", ok));
    } else if failed == 0 {
        job.finish(State::Done, &tr!("Готово · файлов: {0}", ok));
    } else {
        job.finish(State::Failed, &tr!("Готово {0}, ошибок {1}", ok, failed));
    }
}

fn job_state(job: &Job) -> i32 {
    match job.state() {
        _ if !job.is_finished() && job.is_paused() => 2,
        State::Waiting => 1,
        State::Done => 3,
        State::Failed => 4,
        State::Cancelled => 5,
        _ if job.is_finished() => 3,
        _ => 0,
    }
}

impl App {
    /// Новая загрузка на странице «Загрузки».
    pub(crate) fn track(&mut self, title: &str, kind: &'static str, cancel: Arc<AtomicBool>) -> Arc<Job> {
        let job = downloads::manager().start(title, kind, cancel);
        self.downloads_wake();
        job
    }

    /// Запускает обновление страницы и индикатора, если оно стоит.
    pub(crate) fn downloads_wake(&mut self) {
        if !self.downloads.timer.running() {
            self.downloads.timer.start(slint::TimerMode::Repeated, TICK, || {
                with_app(|a| a.downloads_tick());
            });
        }
        self.downloads_tick();
    }

    pub fn downloads_tick(&mut self) {
        let jobs = downloads::manager().all();
        let active: Vec<&Arc<Job>> = jobs.iter().filter(|j| !j.is_finished()).collect();
        for job in &active {
            job.sample();
        }
        let ui = ui_of(self);
        ui.set_dl_active(active.len() as i32);
        if !active.is_empty() {
            let (bytes, size) = active.iter().map(|j| j.totals()).fold((0u64, 0u64), |a, t| (a.0 + t.bytes, a.1 + t.size));
            let fraction = if size > 0 { bytes as f32 / size as f32 } else { active.iter().map(|j| j.fraction()).sum::<f32>() / active.len() as f32 };
            let speed: f64 = active.iter().map(|j| j.speed()).sum();
            let percent = (fraction * 100.0) as u32;
            let text = if active.len() == 1 {
                format!("{}% · {}/{}", percent, format_size(speed as u64), tr!("с"))
            } else {
                tr!("Загрузок: {0} · {1}%", active.len(), percent)
            };
            ui.set_dl_progress(fraction);
            ui.set_dl_text(text.into());
        }
        if ui.get_page() == PAGE {
            self.refresh_downloads();
        }
        let recent = jobs.iter().any(|j| j.finished_at().is_some_and(|t| now() - t < DONE_VISIBLE_SECONDS));
        if active.is_empty() && !recent {
            self.downloads.timer.stop(); // Всё скачано и «Готово» уже показали — не тратим время
        }
    }

    pub(crate) fn refresh_downloads(&mut self) {
        let ui = ui_of(self);
        let jobs = downloads::manager().all();
        ui.set_dl_has_finished(jobs.iter().any(|j| j.is_finished()));
        let rows: Vec<DlJob> = jobs
            .iter()
            .map(|j| {
                let percent = if j.is_finished() { String::new() } else { format!("{}% · ", (j.fraction() * 100.0) as u32) };
                DlJob {
                    id: j.id as i32,
                    title: j.title.as_str().into(),
                    status: format!("{percent}{}", status_line(j)).into(),
                    progress: j.fraction(),
                    state: job_state(j),
                }
            })
            .collect();
        ui.set_dl_jobs(ModelRc::new(VecModel::from(rows)));
        if jobs.is_empty() {
            self.downloads.selected = None;
            return;
        }
        let running = jobs.iter().find(|j| !j.is_finished());
        let current = self.downloads.selected.and_then(|id| jobs.iter().find(|j| j.id == id));
        let job = match current {
            // Новая загрузка важнее законченной, если пользователь не выбрал сам
            Some(j) if !(j.is_finished() && running.is_some() && !self.downloads.picked) => j,
            _ => running.unwrap_or(&jobs[0]),
        };
        self.downloads.selected = Some(job.id);
        ui.set_dl_selected(job.id as i32);
        self.show_download(job);
    }

    fn show_download(&self, job: &Job) {
        let ui = ui_of(self);
        let t = job.totals();
        let running = !job.is_finished();
        let waiting = job.state() == State::Waiting;
        ui.set_dl_title(job.title.as_str().into());
        ui.set_dl_status(status_line(job).into());
        ui.set_dl_job_progress(if job.state() == State::Done { 1.0 } else { job.fraction() });
        ui.set_dl_can_cancel(running);
        ui.set_dl_can_move(waiting);
        ui.set_dl_can_pause(running && !waiting);
        ui.set_dl_paused(job.is_paused());
        ui.set_dl_can_retry(job.can_retry());
        let size = if t.size > 0 { format_size(t.size) } else { "?".into() };
        ui.set_dl_bytes(format!("{} / {size}", format_size(t.bytes)).into());
        let special = job.status_text();
        ui.set_dl_speed(if !running || special.is_some() { "—".into() } else { format!("{}/{}", format_size(job.speed() as u64), tr!("с")).into() });
        ui.set_dl_eta(match special {
            Some(s) => s.into(),
            None if running => format_eta(job.eta()).into(),
            None => "—".into(),
        });
        let mut files = format!("{} / {}", t.files_done, t.files);
        if t.failed > 0 {
            files.push_str(&format!("  {}", tr!("ошибок: {0}", t.failed)));
        }
        ui.set_dl_files_text(files.into());
        let history = job.history();
        let peak = history.iter().cloned().fold(0.0f64, f64::max);
        let chart: Vec<f32> = history.iter().map(|v| if peak > 0.0 { (v / peak) as f32 } else { 0.0 }).collect();
        ui.set_dl_chart(ModelRc::new(VecModel::from(chart)));
        let rows: Vec<DlFile> = job
            .files()
            .into_iter()
            .map(|f| {
                let (state, text) = match f.state {
                    State::Done => (2, format_size(f.size.max(f.done))),
                    State::Failed => (3, f.error.clone()),
                    State::Cancelled => (4, tr!("отменён").to_string()),
                    State::Active => (1, if f.size > 0 { format!("{} / {}", format_size(f.done), format_size(f.size)) } else { format_size(f.done) }),
                    _ => (0, if f.size > 0 { format_size(f.size) } else { String::new() }),
                };
                let progress = if f.size > 0 { (f.done as f64 / f.size as f64).min(1.0) as f32 } else { 0.0 };
                DlFile { name: f.name.as_str().into(), text: text.into(), progress, state }
            })
            .collect();
        ui.set_dl_files(ModelRc::new(VecModel::from(rows)));
    }

    pub fn downloads_select(&mut self, id: u64) {
        let job = downloads::manager().get(id);
        self.downloads.selected = Some(id);
        self.downloads.picked = job.is_some_and(|j| j.is_finished() || j.state() == State::Waiting);
        self.refresh_downloads();
    }

    pub fn downloads_action(&mut self, action: &str) {
        let manager = downloads::manager();
        if action == "clear" {
            manager.clear_finished();
            return self.refresh_downloads();
        }
        let Some(job) = self.downloads.selected.and_then(|id| manager.get(id)) else { return };
        let card = self.card_of(job.id);
        match action {
            "pause" => job.pause(),
            "resume" => job.resume(),
            "up" | "down" => {
                manager.move_job(job.id, if action == "up" { -1 } else { 1 });
                self.downloads.picked = true;
            }
            "retry" => {
                if let Some(id) = card {
                    self.job_retry(id);
                }
            }
            "cancel" => match card {
                Some(id) => self.job_cancel(id),
                None => job.cancel(),
            },
            _ => {}
        }
        if action == "cancel" {
            ui_of(self).set_dl_status(tr!("Отменяем…").into());
        }
        self.downloads_wake();
    }
}

pub fn connect(ui: &crate::AppWindow) {
    ui.on_dl_select(|id| {
        with_app(|a| a.downloads_select(id as u64));
    });
    ui.on_dl_action(|action| {
        with_app(|a| a.downloads_action(&action));
    });
}


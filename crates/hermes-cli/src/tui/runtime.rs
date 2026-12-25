use std::{
    collections::VecDeque,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

use crossterm::event::{
    self, Event as TerminalEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton,
    MouseEvent, MouseEventKind,
};
use crossterm::terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate};
use hermes_core::AgentError;
use tokio::task::JoinHandle;
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

use super::{
    history::InputHistory,
    is_command,
    overlays::{Overlay, OverlayResult},
    runs_alone,
    view::{clock_wait, insert_rows, View},
    Chord, Escape, Event, LiveSegment, LiveTool, Prompt, StreamHandle, ToolOutputSection, Tui,
    TuiMode, TuiState,
};
use crate::app::App;
use crate::goal::{Goal, GoalRow};

const INPUT_POLL: Duration = Duration::from_millis(100);
const SPINNER_INTERVAL: Duration = Duration::from_millis(100);
/// While more input waits, at most one frame in this time.
const FRAME_INTERVAL: Duration = Duration::from_millis(50);

pub async fn run(app: App) -> Result<(), AgentError> {
    run_terminal(app, TuiMode::Fullscreen).await
}

pub async fn run_native(app: App) -> Result<(), AgentError> {
    run_terminal(app, TuiMode::Native).await
}

pub async fn run_mode(app: App, mode: TuiMode) -> Result<(), AgentError> {
    run_terminal(app, mode).await
}

fn terminal_error(error: impl std::fmt::Display) -> AgentError {
    AgentError::Io(error.to_string())
}

/// Feed the context window of the current model to the status bar. The table
/// value is set at once when the shown model changes; the provider's own
/// answer (the real window of a local server, up to 5 s on a dead remote one)
/// comes later as `Event::ContextWindow`, so the start and the keys never wait.
fn refresh_context_limit(
    state: &mut TuiState,
    shown: &mut Option<String>,
    events: &tokio::sync::mpsc::UnboundedSender<Event>,
    app: &App,
) {
    let model = app.current_model.as_str();
    if shown.as_deref() != Some(model) {
        state.set_context_max(Some(
            hermes_intelligence::model_metadata::get_model_context_length(model) as usize,
        ));
        *shown = Some(model.to_owned());
    }
    let agent = app.agent.clone();
    ask_context_window(
        events,
        model,
        async move { agent.main_context_window().await },
    );
}

/// Run `ask` in a task and send its answer as `Event::ContextWindow`.
fn ask_context_window(
    events: &tokio::sync::mpsc::UnboundedSender<Event>,
    model: &str,
    ask: impl std::future::Future<Output = u64> + Send + 'static,
) {
    let events = events.clone();
    let model = model.to_owned();
    tokio::spawn(async move {
        let window = ask.await;
        let _ = events.send(Event::ContextWindow { model, window });
    });
}

/// Take an answer for the status bar. An answer for a model that is not the
/// shown one any more (a switch happened while the server was thinking) is
/// dropped, so it cannot overwrite the value of the new model.
fn apply_context_window(
    state: &mut TuiState,
    shown: Option<&str>,
    model: &str,
    window: u64,
) -> bool {
    if shown != Some(model) || window == 0 {
        return false;
    }
    state.set_context_max(Some(window as usize));
    true
}

fn refresh_effort(state: &mut TuiState, app: &App) {
    state.effort = app.current_effort();
}

enum Turn {
    Input(String),
    Goal,
}

struct RunningTurn {
    task: JoinHandle<(App, Result<(), AgentError>)>,
    agent: std::sync::Arc<hermes_agent::AgentLoop>,
    model: String,
    session_id: String,
    goal: Option<GoalRow>,
    /// The request timing of the agent when the turn began; the end tells from it whether
    /// the turn ran the model.
    timing_before: Option<hermes_agent::RequestTiming>,
    /// The history was not empty when the turn began; an empty one at the end is then a
    /// chat that was cleared.
    had_messages: bool,
}

impl Drop for RunningTurn {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl RunningTurn {
    fn start(mut app: App, turn: Turn, state: &mut TuiState) -> Self {
        state.begin_turn();
        state.pending_input = match &turn {
            // A command or a `!` shell line is not a prompt for the model.
            Turn::Input(input) if !runs_alone(input) => Some(input.clone()),
            Turn::Goal => app.goal.as_ref().map(Goal::next_prompt),
            _ => None,
        };
        let agent = app.agent.clone();
        let model = app.current_model.clone();
        let session_id = app.session_id.clone();
        let goal = app.goal.as_ref().map(Goal::row);
        let timing_before = agent.request_timing();
        let had_messages = !app.messages.is_empty();
        let task = tokio::spawn(async move {
            let result = match turn {
                Turn::Input(input) => app.handle_input(&input).await,
                Turn::Goal => app.continue_goal().await,
            };
            (app, result)
        });
        Self {
            task,
            agent,
            model,
            session_id,
            goal,
            timing_before,
            had_messages,
        }
    }
}

/// What a turn that just ended tells the clocks of the status row.
struct EndedTurn<'a> {
    /// Another chat, or an emptied one: the clocks of the old chat go.
    new_chat: bool,
    /// The history after the turn.
    messages: &'a [hermes_core::Message],
    /// The agent finished by itself: no error, no interrupt, no turn cap.
    finished: bool,
    timing_before: Option<hermes_agent::RequestTiming>,
    timing_after: Option<hermes_agent::RequestTiming>,
}

/// The turn ended with an answer when the history ends with text of the assistant that
/// asks for no tool.
fn ends_with_answer(messages: &[hermes_core::Message]) -> bool {
    messages.last().is_some_and(|message| {
        message.role == hermes_core::MessageRole::Assistant
            && message
                .tool_calls
                .as_ref()
                .is_none_or(|calls| calls.is_empty())
            && message
                .content
                .as_deref()
                .is_some_and(|text| !text.trim().is_empty())
    })
}

/// The todo panel shows the list of one session.
async fn seed_todos(state: &mut TuiState, session: &str) {
    use hermes_tools::backends::todo::{session_file, FileTodoBackend};
    use hermes_tools::tools::todo::TodoBackend;
    let file = session_file(&hermes_config::hermes_home().join("todos.json"), session);
    if let Ok(items) = FileTodoBackend::new(file).snapshot().await {
        state.set_todos(items);
    }
}

async fn run_terminal(mut app: App, mode: TuiMode) -> Result<(), AgentError> {
    let native = mode == TuiMode::Native;
    let inline = mode == TuiMode::Inline;
    let mut tui = Tui::with_scrollback(mode).map_err(terminal_error)?;
    tui.set_theme(crate::skin_engine::startup_theme(&app.config.display));
    let stream = StreamHandle::from(tui.event_sender());
    super::install_clarify(&app.tool_registry, stream.clone());
    // `/yolo` flips approval.require_approval; the flag is re-read at every
    // turn start because the running turn owns the app (and its config).
    let require_approval = Arc::new(AtomicBool::new(app.config.approval.require_approval));
    let allow_permanent = Arc::new(AtomicBool::new(app.config.approval.allow_permanent));
    super::install_approval(
        stream.clone(),
        require_approval.clone(),
        allow_permanent.clone(),
    );
    app.set_stream_handle(Some(stream));
    let mut state = TuiState::for_display(&app.config.display);
    state.extended_keys = tui.extended_keys;
    state.history = InputHistory::load(hermes_config::hermes_home().join(".hermes_history"));
    // A chat opened with `--resume` or `--continue`.
    state.history.add_session(&app.messages);
    // The model whose window the status bar shows; an answer for another one is stale.
    let mut window_model: Option<String> = None;
    let window_events = tui.event_sender();
    refresh_context_limit(&mut state, &mut window_model, &window_events, &app);
    refresh_effort(&mut state, &app);
    // The todo tool broadcasts through a process-wide bus; the dock follows it.
    // Seed from the store so a resumed session's list shows before the first
    // mutation.
    seed_todos(&mut state, &app.session_id).await;
    state.listen_todos(&hermes_tools::tools::todo::todo_events());
    let mut view = View::new(tui.theme());
    view.refresh_branch(&mut state);
    let language = app.config.display.language.as_deref().unwrap_or_default();
    view.set_language(language);
    view.set_timestamps(app.config.display.timestamps);
    view.set_tool_icons(app.config.display.tool_icons);
    let notify_command = app.config.display.notify_command.clone();
    let notify = |key: &str| {
        let message = crate::i18n::active_text(key, &[]);
        super::clipboard::notify(notify_command.as_deref(), &message);
    };
    crate::tui::set_respect_gitignore(app.config.display.respect_gitignore);
    {
        // `FileSearch` already limits events to one per `search` call.
        let sender = tui.event_sender();
        let mut search = crate::tui::FileSearch::new(std::sync::Arc::new(move || {
            let _ = sender.send(Event::FileSearch);
        }));
        if let Ok(cwd) = std::env::current_dir() {
            search.warm_up(&cwd, crate::tui::respect_gitignore());
        }
        state.file_search = Some(search);
    }
    crate::i18n::set_active_language(language);
    {
        let tools = app
            .tool_registry
            .list_tools()
            .into_iter()
            .map(|tool| tool.name)
            .collect();
        let skills = {
            use hermes_skills::SkillStore;
            let store =
                hermes_skills::FileSkillStore::new(hermes_skills::FileSkillStore::default_dir());
            store
                .list()
                .await
                .map(|metas| metas.into_iter().map(|meta| meta.name).collect())
                .unwrap_or_default()
        };
        let system = app
            .config
            .system_prompt
            .as_deref()
            .map(|prompt| prompt.lines().map(str::to_owned).collect())
            .unwrap_or_default();
        let mcp = app
            .config
            .mcp_servers
            .iter()
            .map(|server| match (&server.command, &server.url) {
                (Some(command), _) => format!("{} · stdio · {command}", server.name),
                (None, Some(url)) => format!("{} · http · {url}", server.name),
                _ => format!("{} · stdio", server.name),
            })
            .collect();
        view.set_sections(tools, skills, system, mcp);
    }
    if inline {
        view.set_inline();
    }
    if native {
        view.set_native();
        let title = crate::banner::startup_banner();
        tui.terminal
            .insert_before(2, |buffer| {
                buffer.set_string(0, 0, format!("☤ {title}"), ratatui::style::Style::default());
            })
            .map_err(terminal_error)?;
    }
    let event_sender = tui.event_sender();
    // `kill` ends the loop, so the terminal gets its mode back.
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut terminate = signal(SignalKind::terminate()).map_err(terminal_error)?;
        let sender = event_sender.clone();
        tokio::spawn(async move {
            terminate.recv().await;
            let _ = sender.send(Event::Interrupt);
        });
    }
    // The external editor owns the keyboard: the reader stops while it runs.
    let editor_open = Arc::new(AtomicBool::new(false));
    let reading = Arc::new(tokio::sync::Mutex::new(()));
    let (reader_paused, reader_gate) = (editor_open.clone(), reading.clone());
    let _input_task = tokio::task::spawn_blocking(move || {
        while !event_sender.is_closed() {
            if reader_paused.load(Ordering::SeqCst) {
                std::thread::sleep(INPUT_POLL);
                continue;
            }
            let _reading = reader_gate.blocking_lock();
            let Ok(ready) = event::poll(INPUT_POLL) else {
                break;
            };
            if !ready {
                continue;
            }
            let Ok(raw) = event::read() else { break };
            let input = match raw {
                TerminalEvent::Key(key) if key.kind != KeyEventKind::Release => {
                    Event::Key(normalize_key(key))
                }
                TerminalEvent::Resize(width, height) => Event::Resize(width, height),
                TerminalEvent::Paste(text) => Event::Paste(text),
                TerminalEvent::Mouse(mouse) => match mouse.kind {
                    MouseEventKind::ScrollUp => Event::Scroll(-3),
                    MouseEventKind::ScrollDown => Event::Scroll(3),
                    MouseEventKind::Down(_) | MouseEventKind::Drag(_) | MouseEventKind::Up(_) => {
                        Event::Mouse(mouse)
                    }
                    _ => continue,
                },
                _ => continue,
            };
            if event_sender.send(input).is_err() {
                return;
            }
        }
        let _ = event_sender.send(Event::Interrupt);
    });

    let mut app = Some(app);
    let mut running: Option<RunningTurn> = None;
    let mut next_turn = None;
    let mut last_draw = std::time::Instant::now();
    let mut spinner = tokio::time::interval(SPINNER_INTERVAL);
    spinner.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut deferred_input = VecDeque::new();
    let mut prompts = VecDeque::<std::sync::Arc<Prompt>>::new();
    let mut active_prompt = None::<(std::sync::Arc<Prompt>, Overlay)>;
    let subagent_dir = hermes_config::hermes_home().join("subagents");

    loop {
        state.poll_todos();
        state.poll_subagents(&subagent_dir);
        if active_prompt
            .as_ref()
            .is_some_and(|(prompt, _)| prompt.canceled())
        {
            active_prompt = None;
        }
        if active_prompt.is_none() {
            while let Some(prompt) = prompts.pop_front() {
                if !prompt.canceled() {
                    let overlay = prompt.overlay();
                    active_prompt = Some((prompt, overlay));
                    notify("notify.inputNeeded");
                    break;
                }
            }
        }
        if let Some(app) = app.as_mut() {
            for text in state.pending_transcript.drain(..) {
                if native {
                    app.messages.push(hermes_core::Message::system(text));
                } else {
                    // UI notes stay out of the model request.
                    view.note(&text);
                }
            }
        }
        // History inserts and the frame reach the screen as one synchronized update.
        crossterm::queue!(tui.terminal.backend_mut(), BeginSynchronizedUpdate)
            .map_err(terminal_error)?;
        if app.as_ref().is_some_and(|app| !app.running) {
            break;
        }
        // Keys that wait (a paste, a held key) share one frame.
        let waiting = !deferred_input.is_empty() || !tui.events.is_empty();
        let draw = !waiting || last_draw.elapsed() >= FRAME_INTERVAL;
        if draw {
            last_draw = std::time::Instant::now();
        }
        if let Some(app) = app.as_ref().filter(|_| draw) {
            if native {
                view.insert_native_history(&mut tui.terminal, &app.messages, &state)
                    .map_err(terminal_error)?;
            }
            let goal = app.goal.as_ref().map(Goal::row);
            state.sync_title(Some(&app.messages));
            let frame = tui
                .terminal
                .draw(|frame| {
                    view.render(
                        frame,
                        &mut state,
                        Some(&app.messages),
                        &app.current_model,
                        &app.session_id,
                        goal.as_ref(),
                    );
                })
                .map_err(terminal_error)?;
            write_hyperlinks(!native, frame.buffer, &view.take_links());
        } else if let Some(turn) = running.as_ref().filter(|_| draw) {
            let theme = tui.theme().clone();
            state.sync_title(None);
            let frame = tui
                .terminal
                .draw(|frame| {
                    view.render(
                        frame,
                        &mut state,
                        None,
                        &turn.model,
                        &turn.session_id,
                        turn.goal.as_ref(),
                    );
                    if let Some((_, overlay)) = &active_prompt {
                        overlay.render(frame, &theme);
                    }
                })
                .map_err(terminal_error)?;
            write_hyperlinks(!native, frame.buffer, &view.take_links());
        }
        if inline {
            // Lines that left the window go to the terminal scrollback; draw again after.
            let rows = view.take_flush();
            if !rows.is_empty() {
                insert_rows(&mut tui.terminal, &rows).map_err(terminal_error)?;
                continue;
            }
        }
        crossterm::execute!(tui.terminal.backend_mut(), EndSynchronizedUpdate)
            .map_err(terminal_error)?;

        // kitty image transmits are out-of-band: write them after the frame.
        for escape in view.take_graphics() {
            use std::io::Write;
            let mut out = std::io::stdout();
            let _ = out.write_all(escape.as_bytes());
            let _ = out.flush();
        }

        // Consume neighboring stream events together. Keep the first input event in order.
        let can_start = app.as_ref().is_some_and(|app| {
            next_turn.is_some()
                || !state.queued_inputs.is_empty()
                || (state.input.is_empty() && app.goal.as_ref().is_some_and(Goal::is_active))
        });
        let input = if let Some(input) = deferred_input.pop_front() {
            Some(input)
        } else {
            tokio::select! {
                input = tui.events.recv() => input,
                _ = spinner.tick(), if running.is_some() => {
                    state.tick_spinner();
                    continue;
                }
                completed = async { (&mut running.as_mut().unwrap().task).await }, if running.is_some() => {
                    let (finished, result) = completed.map_err(terminal_error)?;
                    // Another session id, or a history that went empty (`/reset`, `/undo` of the
                    // only exchange), is a new chat: the clocks of the old one must not stay.
                    let (new_chat, timing_before) = running.as_ref().map_or((true, None), |turn| {
                        (
                            turn.session_id != finished.session_id
                                || (turn.had_messages && finished.messages.is_empty()),
                            turn.timing_before,
                        )
                    });
                    running = None;
                    if let Some((prompt, _)) = active_prompt.take() {
                        prompt.finish(None);
                    }
                    for prompt in prompts.drain(..) {
                        prompt.finish(None);
                    }
                    for _ in 0..tui.events.len() {
                        let Ok(event) = tui.events.try_recv() else { break };
                        if let Some(input) = state.apply_stream_event(event, false) {
                            deferred_input.push_back(input);
                        }
                    }
                    let model_turn = state.settle_turn_clocks(EndedTurn {
                        new_chat,
                        messages: &finished.messages,
                        finished: result.is_ok() && finished.last_turn_finished,
                        timing_before,
                        timing_after: finished.agent.request_timing(),
                    });
                    if model_turn {
                        notify("notify.turnDone");
                    }
                    state.processing = false;
                    state.pending_input = None;
                    state.reset_live_output();
                    if new_chat {
                        view.invalidate_history();
                        view.follow_tail();
                        // `/resume` and `/load`: the arrow up finds their inputs.
                        state.history.add_session(&finished.messages);
                        // The events of the old session go first.
                        state.poll_todos();
                        seed_todos(&mut state, &finished.session_id).await;
                    }
                    if let Err(error) = result {
                        state.status_message = error.to_string();
                        state.pending_transcript.push(error.to_string());
                    }
                    view.refresh_branch(&mut state);
                    refresh_effort(&mut state, &finished);
                    refresh_context_limit(&mut state, &mut window_model, &window_events, &finished);
                    let mut finished = finished;
                    // `/undo` gives the removed prompt back, unless a new text is typed.
                    if let Some(draft) = finished.undone.draft.take() {
                        if state.input.is_empty() {
                            state.cursor_position = draft.len();
                            state.input = draft;
                        }
                    }
                    app = Some(finished);
                    continue;
                }
                // Nothing runs: the clocks of the status row still tick, so wake up when the
                // text of one of them changes.
                _ = tokio::time::sleep(clock_wait(&state, std::time::Instant::now())), if running.is_none() => {
                    continue;
                }
                _ = std::future::ready(()), if can_start => {
                    let turn = if let Some(turn) = next_turn.take() {
                        turn
                    } else if let Some(input) = state.take_next_queued() {
                        Turn::Input(input)
                    } else {
                        Turn::Goal
                    };
                    if matches!(&turn, Turn::Input(input) if ["/new", "/reset", "/clear", "/undo", "/redo", "/retry", "/load", "/resume"].iter().any(|c| crate::commands::resolve_command(input.split_whitespace().next().unwrap_or_default()) == crate::commands::Resolved::Command(c))) {
                        view.invalidate_history();
                    }
                    if let Some(app) = app.as_ref() {
                        require_approval.store(
                            app.config.approval.require_approval,
                            std::sync::atomic::Ordering::Relaxed,
                        );
                        allow_permanent.store(
                            app.config.approval.allow_permanent,
                            std::sync::atomic::Ordering::Relaxed,
                        );
                        refresh_context_limit(&mut state, &mut window_model, &window_events, app);
                        refresh_effort(&mut state, app);
                    }
                    let mut next = app.take().unwrap();
                    // Before the turn takes its agent handle: `/steer` and the child
                    // list must see the agent that runs.
                    next.adopt_late_mcp_tools().await;
                    running = Some(RunningTurn::start(next, turn, &mut state));
                    continue;
                }
            }
        };

        let Some(input) = input else { break };
        match input {
            Event::Key(key) => {
                // The second key of a Ctrl+X chord: any key ends the wait, Ctrl+S asks to
                // send now. Any other key goes on below as usual.
                let chord = state.finish_chord(key);
                let send_now_chord = matches!(chord, Chord::SendNow(_));
                // The transcript scrolls while a question waits; a pager scrolls itself.
                let pager = matches!(active_prompt, Some((_, Overlay::Pager(_))));
                if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) && !pager {
                    let height = tui.terminal.size().map_err(terminal_error)?.height;
                    if let Some(hint) = view.page(key.code == KeyCode::PageUp, height) {
                        state.status_message = hint.to_owned();
                    }
                    continue;
                }
                if let Some((prompt, overlay)) = active_prompt.as_mut() {
                    match overlay.key(key) {
                        OverlayResult::Continue => {}
                        OverlayResult::Cancel => {
                            prompt.finish(None);
                            active_prompt = None;
                        }
                        OverlayResult::Pick(answer) => {
                            prompt.finish(Some(answer));
                            active_prompt = None;
                        }
                        OverlayResult::Tell(instruction) => {
                            // The command stays denied; the instruction reaches
                            // the model as steer guidance on the tool result.
                            if let Some(turn) = running.as_ref() {
                                turn.agent.steer(&instruction);
                            }
                            prompt.finish(Some("deny".to_owned()));
                            active_prompt = None;
                        }
                    }
                    continue;
                }
                if control(key, 'c') {
                    // A transcript selection copies first, then the composer's,
                    // and only an empty screen interrupts.
                    if let Some(result) = view.copy_selection() {
                        if let Err(error) = result {
                            state.status_message = format!("Copy failed: {error}");
                        }
                        continue;
                    }
                    match state.copy_selection(super::clipboard::copy_to_clipboard) {
                        Ok(true) => continue,
                        Ok(false) => {}
                        Err(error) => {
                            state.status_message = format!("Copy failed: {error}");
                            continue;
                        }
                    }
                    // The draft goes first (reference): the next press
                    // interrupts the turn.
                    if !state.input.is_empty() {
                        state.clear_draft();
                    } else if let Some(turn) = running.as_ref() {
                        turn.agent.interrupt.interrupt(None);
                        state.status_message = "Interrupting…".into();
                    } else if app
                        .as_ref()
                        .is_some_and(|app| app.goal.as_ref().is_some_and(Goal::is_active))
                    {
                        app.as_mut().unwrap().pause_goal("Interrupted");
                        next_turn = None;
                    } else {
                        break;
                    }
                    continue;
                }
                // A selection is cut first; with no selection Ctrl+X deletes the
                // queue item under edit, like the reference; otherwise it waits for
                // Ctrl+S (send now). The wait is no Esc: `ctrl_x` resets the double Esc.
                if control(key, 'x')
                    && state.ctrl_x(
                        super::clipboard::copy_to_clipboard,
                        &crate::i18n::active_text("status.ctrlXWait", &[]),
                    )
                {
                    continue;
                }
                if control(key, 'l') {
                    // Repaint the screen; the conversation stays.
                    tui.terminal.clear().map_err(terminal_error)?;
                    continue;
                }
                // Alt+G: for terminals that keep Ctrl+G (VS Code, Cursor).
                let alt_g = key.code == KeyCode::Char('g') && key.modifiers == KeyModifiers::ALT;
                if control(key, 'g') || alt_g {
                    let draft = state
                        .paste_tokens
                        .iter()
                        .fold(state.input.clone(), |text, token| {
                            text.replacen(&token.label, &token.text, 1)
                        });
                    editor_open.store(true, Ordering::SeqCst);
                    let keyboard = reading.lock().await;
                    tui.suspend().map_err(terminal_error)?;
                    let edited = edit_in_editor(&draft).await;
                    tui.resume().map_err(terminal_error)?;
                    drop(keyboard);
                    editor_open.store(false, Ordering::SeqCst);
                    match edited {
                        Ok(Some(text)) => state.replace_text(0..state.input.len(), &text),
                        Ok(None) => {}
                        Err(error) => state.status_message = format!("Editor failed: {error}"),
                    }
                    continue;
                }
                if matches!(key.code, KeyCode::Home | KeyCode::End) && state.input.is_empty() {
                    // With text in the composer Home/End stay line keys.
                    let jump = if key.code == KeyCode::Home {
                        isize::MIN / 2
                    } else {
                        isize::MAX / 2
                    };
                    view.scroll(jump);
                    continue;
                }
                if let Some(send_now) = submit_request(&state, key, send_now_chord) {
                    // Ctrl+Enter and the chord Ctrl+X Ctrl+S: send now.
                    // The item under edit, or the one that this chord's Ctrl+X deleted.
                    let chord_text = match chord {
                        Chord::SendNow(text) => text,
                        Chord::None => None,
                    };
                    if let Some(text) = state.take_queue_edit().or(chord_text) {
                        // Enter resubmits the edited item: it leaves the queue and goes
                        // to the front, or runs now when idle. "Send now" does the same
                        // and interrupts for a text that is no command.
                        if !text.trim().is_empty() {
                            state.history.push(&text);
                            if let Some(turn) = running.as_ref() {
                                if requeue_edited(&mut state, text, send_now) {
                                    hand_over_turn(turn, &mut state);
                                }
                            } else {
                                next_turn = Some(Turn::Input(text));
                            }
                        }
                        continue;
                    }
                    let input = state.take_draft();
                    let command = input.trim();
                    if command.is_empty() {
                        match running.as_ref() {
                            Some(turn) if empty_submit_interrupts(&state, send_now) => {
                                hand_over_turn(turn, &mut state);
                            }
                            _ => state.toggle_last_tool_output(),
                        }
                        continue;
                    }
                    state.history.push(command);
                    if command == "/reasoning" {
                        state.toggle_reasoning();
                        view.invalidate_history();
                        continue;
                    }
                    if command == "/verbose" {
                        state.hide_tools = !state.hide_tools;
                        state.status_message = if state.hide_tools {
                            "Tool rows are hidden.".to_string()
                        } else {
                            "Tool rows are shown.".to_string()
                        };
                        view.invalidate_history();
                        continue;
                    }
                    if matches!(command, "/paste" | "/image") || command.starts_with("/image ") {
                        state.attach_command(command).await;
                        continue;
                    }
                    view.follow_tail();
                    if let Some(turn) = running.as_ref() {
                        if command == "/stop" || command == "/goal pause" {
                            turn.agent.interrupt.interrupt(None);
                            // An interrupt of the turn leaves background
                            // sub-agents running: `/stop` stops them too,
                            // `/goal pause` does not.
                            let stopped = if command == "/stop" {
                                turn.agent
                                    .sub_agent_orchestrator()
                                    .map_or(0, |orchestrator| orchestrator.cancel_all())
                            } else {
                                0
                            };
                            state.status_message = if stopped > 0 {
                                format!("Interrupting… Cancelled {stopped} sub-agent(s)")
                            } else {
                                "Interrupting…".into()
                            };
                        } else if let Some(guidance) = command.strip_prefix("/steer ") {
                            if turn.agent.steer(guidance) {
                                state.status_message =
                                    "Steer queued for the next tool result".into();
                            }
                        } else if queue_during_turn(&mut state, input, send_now) {
                            hand_over_turn(turn, &mut state);
                        }
                    } else {
                        next_turn = Some(Turn::Input(input));
                    }
                    continue;
                }
                if key.code == KeyCode::Esc && state.nothing_to_close() {
                    match state.escape(running.is_some()) {
                        Escape::Interrupt => {
                            if let Some(turn) = running.as_ref() {
                                turn.agent.interrupt.interrupt(None);
                                state.status_message = "Interrupting…".into();
                            }
                        }
                        Escape::Rewind => next_turn = Some(Turn::Input("/rewind".into())),
                        Escape::Done => {}
                    }
                    continue;
                }
                state.escape_at = None;
                let quit = state.handle_key(key);
                // The Ctrl+T overlay asked to kill one child or a subtree.
                if let Some((id, subtree)) = state.agents_kill.take() {
                    let orchestrator = app
                        .as_ref()
                        .and_then(|app| app.agent.sub_agent_orchestrator())
                        .or_else(|| {
                            running
                                .as_ref()
                                .and_then(|turn| turn.agent.sub_agent_orchestrator())
                        });
                    let killed = orchestrator.map_or(0, |orchestrator| {
                        if subtree {
                            orchestrator.cancel_subtree(&id)
                        } else {
                            usize::from(orchestrator.cancel(&id))
                        }
                    });
                    state.status_message = format!("Cancelled {killed} sub-agent(s)");
                }
                // The Ctrl+T overlay queued mid-run guidance for one child.
                if let Some((id, text)) = state.agents_steer_send.take() {
                    let orchestrator = app
                        .as_ref()
                        .and_then(|app| app.agent.sub_agent_orchestrator())
                        .or_else(|| {
                            running
                                .as_ref()
                                .and_then(|turn| turn.agent.sub_agent_orchestrator())
                        });
                    let steered = orchestrator
                        .is_some_and(|orchestrator| orchestrator.steer_child(&id, &text));
                    state.status_message = if steered {
                        format!("Steered {id}")
                    } else {
                        format!("Sub-agent {id} is not running")
                    };
                }
                if quit && running.is_none() {
                    break;
                }
            }
            Event::Paste(text) => {
                // A paste is no second key of the chord: the wait ends.
                state.end_chord();
                if let Some((_, overlay)) = active_prompt.as_mut() {
                    overlay.paste(&text);
                } else if text.is_empty() {
                    // A picture in the clipboard arrives as an empty paste.
                    if let Some(path) =
                        super::clipboard::save_image(&hermes_config::hermes_home()).await
                    {
                        state.attach_image(&path);
                    }
                } else {
                    state.paste(&text);
                }
            }
            Event::Prompt(prompt) if running.is_some() => prompts.push_back(prompt),
            Event::Prompt(prompt) => prompt.finish(None),
            Event::Scroll(lines) => view.scroll(lines),
            Event::Mouse(mouse) => {
                // A click is no second key of the chord: the wait ends.
                state.end_chord();
                match view.handle_mouse(mouse) {
                    Some(Err(error)) => state.status_message = format!("Copy failed: {error}"),
                    Some(Ok(())) => {}
                    None => state.handle_mouse(mouse),
                }
            }
            Event::Resize(_, _) => {
                tui.resize_inline().map_err(terminal_error)?;
            }
            Event::Interrupt => break,
            Event::FileSearch => state.file_search_ready(),
            Event::ContextWindow { model, window } => {
                apply_context_window(&mut state, window_model.as_deref(), &model, window);
            }
            input => {
                state.apply_stream_event(input, running.is_some());
                let remaining = tui.events.len();
                for _ in 0..remaining {
                    let Ok(event) = tui.events.try_recv() else {
                        break;
                    };
                    if let Some(input) = state.apply_stream_event(event, running.is_some()) {
                        deferred_input.push_back(input);
                        break;
                    }
                }
            }
        }
    }
    for prompt in prompts {
        prompt.finish(None);
    }
    if let Some((prompt, _)) = active_prompt {
        prompt.finish(None);
    }
    if inline {
        // A turn that ended while keys waited had no frame yet: without this one the view has
        // no answer, and the program leaves without it in the scrollback.
        if let Some(app) = app.as_ref() {
            tui.terminal
                .draw(|frame| {
                    view.render(
                        frame,
                        &mut state,
                        Some(&app.messages),
                        &app.current_model,
                        &app.session_id,
                        None,
                    );
                })
                .map_err(terminal_error)?;
        }
        let rows = view.take_remaining();
        tui.collapse_inline(&rows).map_err(terminal_error)?;
    }
    tui.restore().map_err(terminal_error)
}

/// Edit the draft in `$VISUAL`, `$EDITOR` or vi. `None` keeps the draft.
async fn edit_in_editor(draft: &str) -> std::io::Result<Option<String>> {
    let command = ["VISUAL", "EDITOR"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|v| !v.trim().is_empty()))
        .unwrap_or_else(|| "vi".into());
    let mut words = command.split_whitespace();
    let program = words.next().unwrap_or("vi");
    let path = std::env::temp_dir().join(format!("hermes-draft-{}.md", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    std::io::Write::write_all(&mut options.open(&path)?, draft.as_bytes())?;
    let status = tokio::process::Command::new(program)
        .args(words)
        .arg(&path)
        .status()
        .await;
    let text = std::fs::read_to_string(&path);
    let _ = std::fs::remove_file(&path);
    if !status?.success() {
        return Ok(None);
    }
    let text = text?.trim_end_matches('\n').to_string();
    Ok((!text.is_empty()).then_some(text))
}

fn control(key: KeyEvent, character: char) -> bool {
    key.code == KeyCode::Char(character) && key.modifiers.contains(KeyModifiers::CONTROL)
}

/// Ctrl+Enter: only a terminal with the kitty keyboard protocol reports it.
fn is_ctrl_enter(key: KeyEvent) -> bool {
    key.code == KeyCode::Enter && key.modifiers.contains(KeyModifiers::CONTROL)
}

/// A text sent with Ctrl+Enter or Ctrl+X Ctrl+S during a turn ("send now") takes
/// over the turn when a message waits in the queue that is no slash command.
/// Slash commands never interrupt by themselves: they act as with Enter. A `!`
/// shell line is no command here: it interrupts as it always did.
fn queue_has_plain_message(state: &TuiState) -> bool {
    state.queued_inputs.iter().any(|text| !is_command(text))
}

/// "Send now" of one text interrupts the turn unless the text is a slash command.
fn hands_over(text: &str, send_now: bool) -> bool {
    send_now && !is_command(text)
}

/// The submit step of the key loop: `Some(send_now)` when the key submits the
/// draft (Enter: false, Ctrl+Enter: true) or is the Ctrl+S of an open Ctrl+X
/// chord (true); `None` for any other key.
fn submit_request(state: &TuiState, key: KeyEvent, chord_send_now: bool) -> Option<bool> {
    (chord_send_now || state.is_submit_key(key)).then(|| chord_send_now || is_ctrl_enter(key))
}

/// The queue item under edit goes back to the FRONT of the queue, for Enter and
/// for "send now" alike (as before the queue hints). Returns true when the turn
/// must be interrupted: "send now" with a text that is no slash command.
fn requeue_edited(state: &mut TuiState, text: String, send_now: bool) -> bool {
    let hand_over = hands_over(&text, send_now);
    state.queued_inputs.push_front(text);
    hand_over
}

/// A text submitted while a turn runs. It goes to the back of the queue for
/// Enter and for "send now" alike; "send now" also hands the turn over when a
/// plain message waits, and the next turn takes the plain messages from the
/// front of the queue together. Returns true when the turn must be interrupted.
fn queue_during_turn(state: &mut TuiState, input: String, send_now: bool) -> bool {
    state.queued_inputs.push_back(input);
    send_now && queue_has_plain_message(state)
}

/// "Send now" on an empty composer during a turn interrupts when the queue has
/// work for the next turn. With an empty queue it does what Enter does.
fn empty_submit_interrupts(state: &TuiState, send_now: bool) -> bool {
    send_now && !state.queued_inputs.is_empty()
}

/// Interrupt the turn for the queued text. The goal stays active: the text
/// runs, then the goal goes on (Ctrl+C and `/stop` pause it).
fn hand_over_turn(turn: &RunningTurn, state: &mut TuiState) {
    turn.agent.interrupt.interrupt_for_next_input();
    state.status_message = "Interrupting…".into();
}

/// The keys of the Russian layout (ЙЦУКЕН) and the QWERTY characters on the
/// same physical keys. ё, х, ъ, ж, э, б, ю sit on punctuation keys.
const CYRILLIC_KEYS: &str = "йцукенгшщзхъфывапролджэячсмитьбюёЙЦУКЕНГШЩЗХЪФЫВАПРОЛДЖЭЯЧСМИТЬБЮЁ";
const LATIN_KEYS: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.`QWERTYUIOP{}ASDFGHJKL:\"ZXCVBNM<>~";

/// With the kitty keyboard protocol on, a terminal reports Ctrl+С in the Russian
/// layout as the Cyrillic letter (`\x1b[1089;5u`), where it sent `\x03`
/// before. Shortcuts are bound to Latin letters, so a Cyrillic letter with
/// Ctrl or Alt becomes the Latin letter on the same key. A letter without a
/// modifier is text and stays as it is.
fn layout_key(mut key: KeyEvent) -> KeyEvent {
    if let KeyCode::Char(letter) = key.code {
        if key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
        {
            let latin = CYRILLIC_KEYS
                .chars()
                .position(|cyrillic| cyrillic == letter)
                .and_then(|index| LATIN_KEYS.chars().nth(index));
            if let Some(latin) = latin {
                key.code = KeyCode::Char(latin);
            }
        }
    }
    key
}

/// Every key the reader thread passes on: the layout mapping first, then the
/// control-key mapping (the Russian Ctrl+Х is `[` only after the first step).
/// Kept apart from `layout_key`: that one maps letters, this one maps keys.
fn normalize_key(key: KeyEvent) -> KeyEvent {
    legacy_control_key(layout_key(key))
}

/// With the kitty keyboard protocol on (`DISAMBIGUATE_ESCAPE_CODES`), a
/// terminal reports Ctrl+[, Ctrl+I and Ctrl+M as `CSI 91;5u`, `105;5u` and
/// `109;5u`, which crossterm turns into a letter with Ctrl. They were Esc, Tab
/// and Enter before the protocol, and no handler reads the letter. Only plain
/// Ctrl counts: Ctrl+Shift and Ctrl+Alt combinations are other keys.
fn legacy_control_key(mut key: KeyEvent) -> KeyEvent {
    if key.modifiers != KeyModifiers::CONTROL {
        return key;
    }
    let code = match key.code {
        KeyCode::Char('[') => KeyCode::Esc,
        KeyCode::Char('i') => KeyCode::Tab,
        KeyCode::Char('m') => KeyCode::Enter,
        _ => return key,
    };
    key.code = code;
    key.modifiers = KeyModifiers::NONE;
    key
}

fn contains_cell(area: ratatui::layout::Rect, column: u16, row: u16) -> bool {
    column >= area.x && column < area.x + area.width && row >= area.y && row < area.y + area.height
}

/// Byte offset of the grapheme at a wrapped composer cell.
///
/// The composer puts a two-cell gutter before the text and wraps a grapheme to
/// the next row when it does not fit.
fn grapheme_index_at(input: &str, width: usize, row: usize, column: usize) -> usize {
    let width = width.max(1);
    let mut current_row = 0;
    let mut current_column = 0;
    for (byte, grapheme) in input.grapheme_indices(true) {
        if current_row > row {
            return byte;
        }
        if matches!(grapheme, "\n" | "\r\n") {
            if current_row == row {
                return byte;
            }
            current_row += 1;
            current_column = 0;
            continue;
        }
        let cells = grapheme.width();
        if current_column + cells > width {
            current_row += 1;
            current_column = 0;
        }
        if current_row > row {
            return byte;
        }
        if current_row == row && column < current_column + cells {
            return byte;
        }
        current_column += cells;
    }
    input.len()
}

/// Reasoning kept per block: past this many characters the beginning goes
/// (reference `turnController.ts` `recordReasoningDelta`: over 80 000, keep 60 000).
const REASONING_CAP_CHARS: usize = 80_000;
const REASONING_KEEP_CHARS: usize = 60_000;

/// Cut a long reasoning to its last `REASONING_KEEP_CHARS` characters, never inside a letter.
fn cap_reasoning(text: &mut String) {
    // A character takes at least one byte, so a short byte length rules out the cut
    // without a count; this is the case for almost every delta.
    if text.len() <= REASONING_CAP_CHARS {
        return;
    }
    // `nth` stops after the cap, so a long text is never walked to its end.
    if text.char_indices().nth(REASONING_CAP_CHARS).is_none() {
        return;
    }
    if let Some((start, _)) = text.char_indices().rev().nth(REASONING_KEEP_CHARS - 1) {
        text.drain(..start);
    }
}

impl TuiState {
    fn take_draft(&mut self) -> String {
        let input = self.take_expanded_input();
        self.clear_draft();
        input
    }

    /// A state that starts with the display settings of the config.
    fn for_display(display: &hermes_config::DisplaySettings) -> Self {
        Self {
            show_reasoning: display.show_reasoning,
            ..Self::default()
        }
    }

    /// `/reasoning`: draw the reasoning text of the live screen, or only its header row.
    fn toggle_reasoning(&mut self) {
        self.show_reasoning = !self.show_reasoning;
    }

    /// A turn starts: the note of the earlier turn goes (the status row now shows
    /// notes during a turn, so an old one would look like it belongs to this turn).
    fn begin_turn(&mut self) {
        // The wait of a Ctrl+X chord does not outlive the start of a turn.
        self.end_chord();
        self.status_message.clear();
        self.activity_note = None;
        self.reset_live_output();
        self.processing = true;
        self.turn_started_at = Some(std::time::Instant::now());
    }

    /// A turn ended. Only a turn of the model counts for the clocks of the status row (not a
    /// slash command), and only an answer that came back starts the "answered ago" clock.
    fn finish_turn_clock(&mut self, model_turn: bool, answered: bool) {
        let started = self.turn_started_at.take();
        if let Some(started) = started.filter(|_| model_turn) {
            self.last_turn = Some(started.elapsed());
            if answered {
                self.answered_at = Some(std::time::Instant::now());
            }
        }
    }

    /// A new or another chat opened: its clocks and its title start over.
    fn reset_chat_clock(&mut self) {
        self.chat_opened_at = std::time::Instant::now();
        self.last_turn = None;
        self.answered_at = None;
        self.request_timing = None;
        self.title = None;
    }

    /// A new or another chat opened: what the old one left on the status row and in the
    /// settled rows goes with its clocks.
    pub(super) fn open_new_chat(&mut self) {
        self.usage = None;
        self.tool_outcomes.clear();
        self.reset_chat_clock();
    }

    /// The clocks of the status row at the end of a turn. The model ran when the plain input
    /// went to it, or when the agent counted a request that the timing before the turn did not
    /// hold (a slash command such as `/retry` or `/plan`); a reset or a rebuilt agent starts
    /// a new count, so only a changed timing proves a request. `/help` moves no clock.
    fn settle_turn_clocks(&mut self, ended: EndedTurn<'_>) -> bool {
        let requested = ended.timing_after.is_some() && ended.timing_after != ended.timing_before;
        let model_turn = self.pending_input.is_some() || requested;
        self.finish_turn_clock(
            model_turn,
            ended.finished && ends_with_answer(ended.messages),
        );
        if ended.new_chat {
            self.open_new_chat();
        }
        // The agent may still hold the timing of the old chat (`/load`, `/undo`): it counts
        // for a new chat only when this turn made a request.
        if !ended.new_chat || requested {
            self.request_timing = ended.timing_after;
        }
        model_turn
    }

    /// The title of the chat is the first line of its first user message. While the first
    /// turn runs the history is out of reach, so the text that was just sent stands in.
    fn sync_title(&mut self, messages: Option<&[hermes_core::Message]>) {
        let first = match messages {
            Some(messages) => messages
                .iter()
                .find(|message| message.role == hermes_core::MessageRole::User)
                .and_then(|message| message.content.as_deref()),
            None if self.title.is_some() => return,
            None => self.pending_input.as_deref(),
        };
        self.title = first
            .map(crate::commands::title_from_text)
            .filter(|title| !title.is_empty());
    }

    fn reset_live_output(&mut self) {
        self.live.clear();
        self.stream_muted = false;
        self.stream_needs_break = false;
    }

    /// The first live content of a turn (reasoning, answer text, a tool start)
    /// proves the model is not silent: the wait note goes. Only that note: when
    /// the status row shows another text now, that text stays.
    fn drop_activity_note(&mut self) {
        if self.activity_note.take().as_deref() == Some(self.status_message.as_str()) {
            self.status_message.clear();
        }
    }

    /// Answer text joins the last segment when that is text, else it opens one.
    pub(super) fn push_text(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.drop_activity_note();
        if !matches!(self.live.last(), Some(LiveSegment::Text(_))) {
            self.live.push(LiveSegment::Text(String::new()));
        }
        if let Some(LiveSegment::Text(kept)) = self.live.last_mut() {
            kept.push_str(text);
        }
    }

    /// Reasoning joins the last segment when that is reasoning, else it opens one.
    pub(super) fn push_reasoning(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.drop_activity_note();
        if !matches!(self.live.last(), Some(LiveSegment::Reasoning(_))) {
            self.live.push(LiveSegment::Reasoning(String::new()));
        }
        if let Some(LiveSegment::Reasoning(kept)) = self.live.last_mut() {
            kept.push_str(text);
            cap_reasoning(kept);
        }
    }

    /// A tool start closes the text before it and keeps its place on the screen.
    pub(super) fn start_tool(
        &mut self,
        call_id: String,
        name: String,
        arguments: serde_json::Value,
        preview: Option<String>,
    ) {
        self.drop_activity_note();
        self.live.push(LiveSegment::Tool(Box::new(LiveTool {
            call_id,
            name,
            arguments,
            preview,
            section: None,
            is_error: false,
            elapsed: None,
            started: std::time::Instant::now(),
        })));
    }

    /// A completion without an output drops the call row, as the old active list did.
    pub(super) fn end_tool(&mut self, call_id: &str) {
        let running = self.live.iter().position(|segment| match segment {
            LiveSegment::Tool(tool) => tool.call_id == call_id && tool.section.is_none(),
            _ => false,
        });
        if let Some(index) = running {
            self.live.remove(index);
        }
    }

    /// The result fills the running call with the same call id; the segment does
    /// not move. Time and error flag outlive the turn in `tool_outcomes`.
    pub(super) fn tool_result(
        &mut self,
        call_id: &str,
        name: &str,
        output: &str,
        is_error: bool,
        elapsed: std::time::Duration,
    ) {
        self.tool_outcomes
            .insert(call_id.to_owned(), (elapsed, is_error));
        let index = self.live.iter().position(|segment| match segment {
            LiveSegment::Tool(tool) => tool.call_id == call_id && tool.section.is_none(),
            _ => false,
        });
        let mut section = ToolOutputSection::new(name.to_owned(), output.to_owned());
        if let Some(LiveSegment::Tool(tool)) = index.and_then(|i| self.live.get_mut(i)) {
            section.preview = tool.preview.clone();
            tool.section = Some(section);
            tool.is_error = is_error;
            tool.elapsed = Some(elapsed);
            return;
        }
        // A result whose start this turn did not see still gets a row.
        self.live.push(LiveSegment::Tool(Box::new(LiveTool {
            call_id: call_id.to_owned(),
            name: name.to_owned(),
            arguments: serde_json::Value::Null,
            preview: None,
            section: Some(section),
            is_error,
            elapsed: Some(elapsed),
            started: std::time::Instant::now(),
        })));
    }

    /// Track a left-button click or drag inside the input field as a cell selection.
    fn handle_mouse(&mut self, mouse: MouseEvent) {
        let Some(area) = self.input_area else {
            return;
        };
        if area.width == 0 || area.height == 0 {
            return;
        }
        match mouse.kind {
            MouseEventKind::Down(MouseButton::Left) => {
                if contains_cell(area, mouse.column, mouse.row) {
                    self.mouse_dragging = true;
                    let position = self.position_at_cell(area, mouse.column, mouse.row);
                    self.selection_anchor = Some(position);
                    self.cursor_position = position;
                    self.clear_completions();
                } else {
                    self.mouse_dragging = false;
                }
            }
            MouseEventKind::Drag(MouseButton::Left) if self.mouse_dragging => {
                let column = mouse.column.clamp(area.x, area.x + area.width - 1);
                let row = mouse.row.clamp(area.y, area.y + area.height - 1);
                self.cursor_position = self.position_at_cell(area, column, row);
            }
            MouseEventKind::Up(MouseButton::Left) => self.mouse_dragging = false,
            _ => {}
        }
    }

    /// Byte offset in the input for a cell of the input field.
    fn position_at_cell(&self, area: ratatui::layout::Rect, column: u16, row: u16) -> usize {
        let width = usize::from(area.width.saturating_sub(2)).max(1);
        // A long draft is scrolled: the first row of the field is row `input_top`.
        let row = self.input_top + usize::from(row.saturating_sub(area.y));
        let column = usize::from(column.saturating_sub(area.x + 2));
        grapheme_index_at(&self.input, width, row, column)
    }

    fn apply_stream_event(&mut self, event: Event, live: bool) -> Option<Event> {
        match event {
            Event::Message(message) => {
                // Multi-line output (help, tables) would be cut to its last line
                // in the status bar, so it goes to the transcript instead. It
                // also ends an activity note ("Review started…"): the output
                // is on the screen, the note would be stale.
                if message.contains('\n') {
                    self.pending_transcript.push(message);
                    self.drop_activity_note();
                } else {
                    self.status_message = message;
                    self.activity_note = None;
                }
            }
            Event::Usage(usage) => self.usage = Some(usage),
            Event::Activity(note) => {
                self.activity_note = Some(note.clone());
                self.status_message = note;
            }
            Event::StreamDelta(text) if live => self.push_text(&text),
            Event::StreamChunk(chunk) if live => {
                if let Some(usage) = chunk.usage {
                    self.usage = Some(usage);
                }
                if let Some(delta) = chunk.delta {
                    if let Some(extra) = delta.extra.as_ref() {
                        match extra.get("control").and_then(|value| value.as_str()) {
                            Some("mute_post_response") => {
                                self.stream_muted = extra
                                    .get("enabled")
                                    .and_then(|value| value.as_bool())
                                    .unwrap_or(false);
                            }
                            Some("stream_break") => self.stream_needs_break = true,
                            _ => {}
                        }
                        if let Some(thinking) =
                            extra.get("thinking").and_then(|value| value.as_str())
                        {
                            self.push_reasoning(thinking);
                        }
                    }
                    if let Some(text) = delta.content.filter(|_| !self.stream_muted) {
                        // The break only separates paragraphs of one text block; a block
                        // that opens after reasoning or a tool already starts on its own row.
                        if std::mem::take(&mut self.stream_needs_break)
                            && matches!(self.live.last(), Some(LiveSegment::Text(_)))
                        {
                            self.push_text("\n\n");
                        }
                        self.push_text(&text);
                    }
                }
            }
            Event::Tool {
                call_id,
                name,
                arguments,
                active,
                preview,
            } if live => {
                if active {
                    self.start_tool(call_id, name, arguments, preview);
                } else {
                    self.end_tool(&call_id);
                }
            }
            Event::ToolResult {
                call_id,
                name,
                output,
                is_error,
                elapsed,
            } if live => self.tool_result(&call_id, &name, &output, is_error, elapsed),
            // The last results of a turn can reach the queue after its task ended. The live rows
            // are gone then, but the settled row still reads the time and the error flag here.
            Event::ToolResult {
                call_id,
                is_error,
                elapsed,
                ..
            } => {
                self.tool_outcomes.insert(call_id, (elapsed, is_error));
            }
            Event::AgentDone
            | Event::StreamChunk(_)
            | Event::StreamDelta(_)
            | Event::Tool { .. } => {}
            input => return Some(input),
        }
        None
    }
}

/// Write the OSC-8 hyperlinks of a completed frame; absolute cursor addressing
/// is only correct in fullscreen mode.
fn write_hyperlinks(
    fullscreen: bool,
    buffer: &ratatui::buffer::Buffer,
    links: &[(String, String)],
) {
    if !fullscreen || links.is_empty() {
        return;
    }
    use std::io::Write;
    let mut out = std::io::stdout();
    let _ = out.write_all(hyperlink_escapes(buffer, links).as_bytes());
    let _ = out.flush();
}

/// OSC-8 escapes that wrap every drawn occurrence of a recorded link with its
/// target. Saves and restores the cursor and resets the attributes afterwards.
fn hyperlink_escapes(buffer: &ratatui::buffer::Buffer, links: &[(String, String)]) -> String {
    let mut out = String::from("\x1b7");
    for (text, url) in links {
        for (x, y) in link_positions(buffer, text) {
            let style = buffer[(x, y)].style();
            out.push_str(&format!(
                "\x1b[{};{}H{}\x1b]8;;{}\x1b\\{text}\x1b]8;;\x1b\\\x1b[0m",
                y + 1,
                x + 1,
                sgr(style),
                url
            ));
        }
    }
    out.push_str("\x1b8");
    out
}

/// Top-left cells of every visible occurrence of `text`, matched against the
/// frame buffer row by row.
fn link_positions(buffer: &ratatui::buffer::Buffer, text: &str) -> Vec<(u16, u16)> {
    let area = buffer.area;
    let mut hits = Vec::new();
    if text.is_empty() {
        return hits;
    }
    for y in area.y..area.bottom() {
        let cells: Vec<(u16, String)> = (area.x..area.right())
            .map(|x| (x, buffer[(x, y)].symbol().to_string()))
            .collect();
        let row: String = cells.iter().map(|(_, symbol)| symbol.as_str()).collect();
        let mut offsets = Vec::with_capacity(cells.len());
        let mut offset = 0;
        for (_, symbol) in &cells {
            offsets.push(offset);
            offset += symbol.len();
        }
        let mut start = 0;
        while let Some(found) = row[start..].find(text) {
            let index = start + found;
            if let Some(cell) = offsets.iter().rposition(|offset| *offset <= index) {
                hits.push((cells[cell].0, y));
            }
            start = index + text.len();
        }
    }
    hits
}

/// ANSI SGR parameters for a style, matching what the frame drew in the cell.
fn sgr(style: ratatui::style::Style) -> String {
    use ratatui::style::Modifier;
    let mut codes: Vec<String> = Vec::new();
    if let Some(color) = style.fg {
        codes.extend(color_code(color, true));
    }
    if let Some(color) = style.bg {
        codes.extend(color_code(color, false));
    }
    let modifier_codes = [
        (Modifier::BOLD, 1),
        (Modifier::DIM, 2),
        (Modifier::ITALIC, 3),
        (Modifier::UNDERLINED, 4),
        (Modifier::SLOW_BLINK, 5),
        (Modifier::RAPID_BLINK, 6),
        (Modifier::REVERSED, 7),
        (Modifier::HIDDEN, 8),
        (Modifier::CROSSED_OUT, 9),
    ];
    for (modifier, code) in modifier_codes {
        if style.add_modifier.contains(modifier) {
            codes.push(code.to_string());
        }
    }
    if codes.is_empty() {
        String::new()
    } else {
        format!("\x1b[{}m", codes.join(";"))
    }
}

fn color_code(color: ratatui::style::Color, foreground: bool) -> Vec<String> {
    use ratatui::style::Color;
    let base = if foreground { 30 } else { 40 };
    match color {
        Color::Reset => Vec::new(),
        Color::Black => vec![base.to_string()],
        Color::Red => vec![(base + 1).to_string()],
        Color::Green => vec![(base + 2).to_string()],
        Color::Yellow => vec![(base + 3).to_string()],
        Color::Blue => vec![(base + 4).to_string()],
        Color::Magenta => vec![(base + 5).to_string()],
        Color::Cyan => vec![(base + 6).to_string()],
        Color::Gray => vec![(base + 7).to_string()],
        Color::DarkGray => vec![(base + 60).to_string()],
        Color::LightRed => vec![(base + 61).to_string()],
        Color::LightGreen => vec![(base + 62).to_string()],
        Color::LightYellow => vec![(base + 63).to_string()],
        Color::LightBlue => vec![(base + 64).to_string()],
        Color::LightMagenta => vec![(base + 65).to_string()],
        Color::LightCyan => vec![(base + 66).to_string()],
        Color::White => vec![(base + 67).to_string()],
        Color::Indexed(index) => vec![
            (if foreground { 38 } else { 48 }).to_string(),
            "5".to_string(),
            index.to_string(),
        ],
        Color::Rgb(r, g, b) => vec![
            (if foreground { 38 } else { 48 }).to_string(),
            "2".to_string(),
            r.to_string(),
            g.to_string(),
            b.to_string(),
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_result_fills_a_section_and_toggling_changes_its_rows() {
        let mut state = TuiState::default();
        state.apply_stream_event(
            Event::ToolResult {
                call_id: "c1".into(),
                name: "read_file".into(),
                output: "a\nb\nc\nd\ne".into(),
                is_error: false,
                elapsed: std::time::Duration::ZERO,
            },
            true,
        );
        assert_eq!(state.tool_sections().len(), 1);
        assert_eq!(state.tool_sections()[0].tool_name, "read_file");
        let collapsed = state.tool_sections()[0].display_text().lines().count();
        state.toggle_last_tool_output();
        assert!(state.tool_sections()[0].is_expanded);
        assert!(state.tool_sections()[0].display_text().lines().count() > collapsed);
    }

    #[test]
    fn stream_deltas_coalesce_into_one_buffer_and_reset_after_the_turn() {
        let mut state = TuiState::default();
        state.apply_stream_event(Event::StreamDelta("Hel".into()), true);
        state.apply_stream_event(Event::StreamDelta("lo".into()), true);
        assert_eq!(state.live_text(), "Hello");
        // A late delta after the turn ended does not extend the transcript.
        state.apply_stream_event(Event::StreamDelta(" late".into()), false);
        assert_eq!(state.live_text(), "Hello");
        state.reset_live_output();
        assert!(state.live_text().is_empty());
    }

    #[test]
    fn multiline_message_goes_to_transcript_and_single_line_to_status() {
        let mut state = TuiState::default();
        state.apply_stream_event(Event::Message("ready".into()), false);
        assert_eq!(state.status_message, "ready");
        assert!(state.pending_transcript.is_empty());
        state.apply_stream_event(Event::Message("line one\nline two".into()), false);
        assert_eq!(state.pending_transcript, ["line one\nline two"]);
        assert_eq!(state.status_message, "ready");
    }

    #[test]
    fn a_multiline_message_drops_the_activity_note_from_the_status_row() {
        let mut state = TuiState::default();
        state.apply_stream_event(Event::Activity("Review started…".into()), false);
        assert_eq!(state.status_message, "Review started…");
        state.apply_stream_event(Event::Message("verdict\nline two".into()), false);
        assert_eq!(state.pending_transcript, ["verdict\nline two"]);
        assert_eq!(state.status_message, "");
        assert!(state.activity_note.is_none());
    }

    #[test]
    fn a_multiline_message_keeps_a_status_text_that_is_not_the_activity_note() {
        let mut state = TuiState::default();
        state.apply_stream_event(Event::Activity("Review started…".into()), false);
        // The key handler writes the status row directly over the note.
        state.status_message = "Interrupting…".into();
        state.apply_stream_event(Event::Message("verdict\nline two".into()), false);
        assert_eq!(state.status_message, "Interrupting…");
    }

    #[tokio::test]
    async fn context_window_answer_comes_later_and_never_blocks_the_caller() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let (open_gate, gate) = tokio::sync::oneshot::channel::<()>();

        // A dead remote server answers late; the caller must not wait for it. The
        // gate holds the answer back until the caller has checked the channel.
        ask_context_window(&tx, "ollama:qwen:latest", async {
            let _ = gate.await;
            8_192
        });

        assert!(rx.try_recv().is_err(), "no answer yet");
        open_gate.send(()).unwrap();
        match rx.recv().await {
            Some(Event::ContextWindow { model, window }) => {
                assert_eq!(model, "ollama:qwen:latest");
                assert_eq!(window, 8_192);
            }
            other => panic!("expected the window answer, got {other:?}"),
        }
    }

    #[test]
    fn context_window_answer_of_an_old_model_is_dropped() {
        let mut state = TuiState::default();
        state.set_context_max(Some(128_000));

        // The user switched to "gpt-4o" while the server of "ollama:qwen" thought.
        assert!(!apply_context_window(
            &mut state,
            Some("gpt-4o"),
            "ollama:qwen",
            8_192
        ));
        assert_eq!(state.context_max, Some(128_000));

        assert!(apply_context_window(
            &mut state,
            Some("ollama:qwen"),
            "ollama:qwen",
            8_192
        ));
        assert_eq!(state.context_max, Some(8_192));
        // A zero window is no answer.
        assert!(!apply_context_window(
            &mut state,
            Some("ollama:qwen"),
            "ollama:qwen",
            0
        ));
        assert_eq!(state.context_max, Some(8_192));
    }

    #[test]
    fn tool_result_clears_the_active_tool_row() {
        let mut state = TuiState::default();
        state.apply_stream_event(
            Event::Tool {
                call_id: "c1".into(),
                name: "shell".into(),
                arguments: serde_json::Value::Null,
                active: true,
                preview: None,
            },
            true,
        );
        let active: Vec<_> = state
            .running_tools()
            .iter()
            .map(|tool| tool.name.as_str())
            .collect();
        assert_eq!(active, ["shell"]);
        state.apply_stream_event(
            Event::ToolResult {
                call_id: "c1".into(),
                name: "shell".into(),
                output: "ok".into(),
                is_error: false,
                elapsed: std::time::Duration::ZERO,
            },
            true,
        );
        assert!(state.running_tools().is_empty());
        assert_eq!(state.tool_sections().len(), 1);
    }

    #[test]
    fn tool_icon_event_preview_survives_tool_completion() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let stream = StreamHandle::from(tx);
        let mut state = TuiState::default();
        stream.send_tool(
            "call_1",
            "read_file",
            &serde_json::json!({"path": "notes.md"}),
            true,
            Some("notes.md".into()),
        );
        state.apply_stream_event(rx.try_recv().unwrap(), true);
        assert_eq!(
            state.running_tools()[0].preview.as_deref(),
            Some("notes.md")
        );
        assert_eq!(state.running_tools()[0].call_id, "call_1");
        assert_eq!(
            state.running_tools()[0].arguments,
            serde_json::json!({"path": "notes.md"})
        );

        stream.send_tool_result(&hermes_agent::ToolDone {
            call_id: "call_1",
            name: "read_file",
            output: "ok",
            is_error: false,
            elapsed: std::time::Duration::from_millis(40),
        });
        state.apply_stream_event(rx.try_recv().unwrap(), true);
        assert_eq!(
            state.tool_sections()[0].preview.as_deref(),
            Some("notes.md")
        );
    }

    /// Two `terminal` calls run at once and the second ends first: each result
    /// fills the row of its own call id, with its own preview, error flag and time.
    #[test]
    fn parallel_same_name_calls_get_their_own_result_by_call_id() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let stream = StreamHandle::from(tx);
        let mut state = TuiState::default();
        for (id, command) in [("call_a", "echo first"), ("call_b", "exit 7")] {
            stream.send_tool(
                id,
                "terminal",
                &serde_json::json!({ "command": command }),
                true,
                Some(command.into()),
            );
        }
        let second = hermes_agent::ToolDone {
            call_id: "call_b",
            name: "terminal",
            output: "second result\n[exit code: 7]",
            is_error: true,
            elapsed: std::time::Duration::from_millis(30),
        };
        stream.send_tool_result(&second);
        while let Ok(event) = rx.try_recv() {
            state.apply_stream_event(event, true);
        }
        // Only the second row is filled; the first still runs.
        let running: Vec<_> = state
            .running_tools()
            .iter()
            .map(|t| t.call_id.clone())
            .collect();
        assert_eq!(running, ["call_a"]);
        let sections = state.tool_sections();
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].output, "second result\n[exit code: 7]");
        assert_eq!(sections[0].preview.as_deref(), Some("exit 7"));

        stream.send_tool_result(&hermes_agent::ToolDone {
            call_id: "call_a",
            name: "terminal",
            output: "first result",
            is_error: false,
            elapsed: std::time::Duration::from_millis(900),
        });
        while let Ok(event) = rx.try_recv() {
            state.apply_stream_event(event, true);
        }
        assert!(state.running_tools().is_empty());
        let sections = state.tool_sections();
        // The rows keep the order of the starts, not of the results.
        assert_eq!(sections[0].output, "first result");
        assert_eq!(sections[0].preview.as_deref(), Some("echo first"));
        assert_eq!(sections[1].output, "second result\n[exit code: 7]");
        assert_eq!(sections[1].preview.as_deref(), Some("exit 7"));
        let rows: Vec<_> = state
            .live
            .iter()
            .filter_map(|segment| match segment {
                LiveSegment::Tool(tool) => {
                    Some((tool.call_id.as_str(), tool.is_error, tool.elapsed))
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("call_a", false, Some(std::time::Duration::from_millis(900))),
                ("call_b", true, Some(std::time::Duration::from_millis(30))),
            ]
        );
        // Time and error flag stay for the whole chat, after the live rows are gone.
        state.reset_live_output();
        assert_eq!(
            state.tool_outcomes.get("call_a"),
            Some(&(std::time::Duration::from_millis(900), false))
        );
        assert_eq!(
            state.tool_outcomes.get("call_b"),
            Some(&(std::time::Duration::from_millis(30), true))
        );
    }

    #[test]
    fn a_result_drained_after_the_turn_ended_keeps_its_time_and_error_flag() {
        let mut state = TuiState::default();
        state.apply_stream_event(
            Event::ToolResult {
                call_id: "late".into(),
                name: "terminal".into(),
                output: "[Tool execution cancelled — terminal was abandoned: interrupt requested]"
                    .into(),
                is_error: true,
                elapsed: std::time::Duration::from_millis(1_900),
            },
            false,
        );
        // The settled row reads the outcome; the live rows are gone with the turn.
        assert_eq!(
            state.tool_outcomes.get("late"),
            Some(&(std::time::Duration::from_millis(1_900), true))
        );
        assert!(state.live.is_empty());
    }

    fn timing(count: u32) -> hermes_agent::RequestTiming {
        hermes_agent::RequestTiming {
            count,
            total: Duration::from_secs(u64::from(count)),
            last: Duration::from_secs(1),
            last_ended: std::time::Instant::now(),
        }
    }

    fn answer() -> Vec<hermes_core::Message> {
        vec![
            hermes_core::Message::user("q"),
            hermes_core::Message::assistant("a"),
        ]
    }

    fn ended(
        messages: &[hermes_core::Message],
        before: Option<hermes_agent::RequestTiming>,
        after: Option<hermes_agent::RequestTiming>,
    ) -> EndedTurn<'_> {
        EndedTurn {
            new_chat: false,
            messages,
            finished: true,
            timing_before: before,
            timing_after: after,
        }
    }

    /// A state in a turn that just began, with the clocks of an earlier turn.
    fn state_with_old_clocks() -> (TuiState, std::time::Instant) {
        let old_answer = std::time::Instant::now() - Duration::from_secs(30);
        let mut state = TuiState::default();
        state.last_turn = Some(Duration::from_secs(16));
        state.answered_at = Some(old_answer);
        state.request_timing = Some(timing(1));
        state.begin_turn();
        (state, old_answer)
    }

    #[test]
    fn a_slash_command_that_ran_the_model_moves_the_clocks() {
        // `/retry`, `/plan`, `/review` and skill commands carry no pending input.
        let (mut state, old_answer) = state_with_old_clocks();
        assert!(state.pending_input.is_none());
        let after = timing(2);
        state.settle_turn_clocks(ended(&answer(), state.request_timing, Some(after)));
        assert_ne!(state.last_turn, Some(Duration::from_secs(16)));
        assert!(state.answered_at.is_some_and(|at| at > old_answer));
        assert_eq!(state.request_timing, Some(after));
    }

    #[test]
    fn a_slash_command_without_a_request_moves_no_clock() {
        // `/help`: the agent counted nothing, so the timing is the one from before.
        let (mut state, old_answer) = state_with_old_clocks();
        let held = state.request_timing;
        state.settle_turn_clocks(ended(&answer(), held, held));
        assert_eq!(state.last_turn, Some(Duration::from_secs(16)));
        assert_eq!(state.answered_at, Some(old_answer));
        assert_eq!(state.request_timing, held);
    }

    #[test]
    fn a_rebuilt_or_reset_agent_is_told_from_a_request_by_its_timing() {
        // The loop was reset inside the turn: its count starts over, and a request after
        // the reset still shows as another timing than the one before the turn.
        let (mut state, _) = state_with_old_clocks();
        state.settle_turn_clocks(ended(&answer(), Some(timing(5)), Some(timing(1))));
        assert_ne!(state.last_turn, Some(Duration::from_secs(16)));
        // A reset without a request leaves no timing at all.
        let (mut state, old_answer) = state_with_old_clocks();
        state.settle_turn_clocks(ended(&answer(), Some(timing(5)), None));
        assert_eq!(state.last_turn, Some(Duration::from_secs(16)));
        assert_eq!(state.answered_at, Some(old_answer));
    }

    #[test]
    fn a_plain_input_counts_for_the_clocks_even_without_a_counted_request() {
        let (mut state, _) = state_with_old_clocks();
        state.pending_input = Some("привет".into());
        state.settle_turn_clocks(ended(&answer(), None, None));
        assert_ne!(state.last_turn, Some(Duration::from_secs(16)));
    }

    #[test]
    fn the_answer_clock_starts_only_when_the_turn_ended_with_an_answer() {
        let cancelled = vec![
            hermes_core::Message::user("sleep"),
            hermes_core::Message::tool_result(
                "c",
                "[Tool execution cancelled — terminal was abandoned: interrupt requested]",
            ),
        ];
        let asks = vec![
            hermes_core::Message::user("q"),
            hermes_core::Message::assistant_with_tool_calls(
                Some("look".into()),
                vec![hermes_core::ToolCall {
                    id: "c".into(),
                    function: hermes_core::FunctionCall {
                        name: "terminal".into(),
                        arguments: "{}".into(),
                    },
                }],
            ),
        ];
        let done = answer();
        let empty: Vec<hermes_core::Message> = Vec::new();
        let cases = [
            // Ctrl+C in a tool: the history ends with the cancelled result.
            (true, &cancelled, false),
            // The agent said it did not finish, with text of the assistant at the end.
            (false, &done, false),
            // The last message asks for a tool.
            (true, &asks, false),
            (true, &empty, false),
            (true, &done, true),
        ];
        for (finished, messages, starts) in cases {
            let (mut state, old_answer) = state_with_old_clocks();
            state.pending_input = Some("q".into());
            let mut turn = ended(messages, None, Some(timing(2)));
            turn.finished = finished;
            state.settle_turn_clocks(turn);
            // The turn counted for `⏲` in every case.
            assert_ne!(
                state.last_turn,
                Some(Duration::from_secs(16)),
                "{messages:?}"
            );
            let moved = state.answered_at != Some(old_answer);
            assert_eq!(moved, starts, "finished {finished}: {messages:?}");
        }
    }

    #[test]
    fn a_new_chat_drops_the_clocks_of_the_old_one() {
        // `/reset` keeps the session id and empties the history; the agent may still hold
        // the timing of the old chat (`/undo`, `/load`).
        let (mut state, _) = state_with_old_clocks();
        let held = state.request_timing;
        state.chat_opened_at = std::time::Instant::now() - Duration::from_secs(8 * 3600);
        state.title = Some("old chat".into());
        state
            .tool_outcomes
            .insert("old".into(), (Duration::from_secs(1), false));
        let mut turn = ended(&[], held, held);
        turn.new_chat = true;
        state.settle_turn_clocks(turn);
        assert_eq!(state.last_turn, None);
        assert_eq!(state.answered_at, None);
        assert_eq!(state.request_timing, None);
        assert_eq!(state.title, None);
        assert!(state.tool_outcomes.is_empty());
        assert!(state.chat_opened_at.elapsed() < Duration::from_secs(3600));
    }

    #[test]
    fn a_new_chat_that_made_a_request_keeps_its_timing() {
        let (mut state, _) = state_with_old_clocks();
        let fresh = timing(1);
        let messages = answer();
        let mut turn = ended(&messages, state.request_timing, Some(fresh));
        turn.new_chat = true;
        state.settle_turn_clocks(turn);
        assert_eq!(state.request_timing, Some(fresh));
    }

    #[test]
    fn ctrl_l_opens_a_chat_without_the_clocks_of_the_old_one() {
        let (mut state, _) = state_with_old_clocks();
        state.finish_turn_clock(true, true);
        state.chat_opened_at = std::time::Instant::now() - Duration::from_secs(8 * 3600);
        state.title = Some("old chat".into());
        state
            .tool_outcomes
            .insert("old".into(), (Duration::from_secs(1), false));
        state.open_new_chat();
        assert_eq!(state.last_turn, None);
        assert_eq!(state.answered_at, None);
        assert_eq!(state.request_timing, None);
        assert_eq!(state.title, None);
        assert!(state.usage.is_none() && state.tool_outcomes.is_empty());
        assert!(state.chat_opened_at.elapsed() < Duration::from_secs(3600));
    }

    #[test]
    fn a_history_ends_with_an_answer_only_with_text_of_the_assistant() {
        assert!(ends_with_answer(&answer()));
        assert!(!ends_with_answer(&[]));
        assert!(!ends_with_answer(&answer()[..1]));
        assert!(!ends_with_answer(&[hermes_core::Message::assistant("  ")]));
    }

    fn mouse(kind: MouseEventKind, column: u16, row: u16) -> MouseEvent {
        MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::NONE,
        }
    }

    #[test]
    fn hyperlink_escapes_wrap_the_drawn_link_text() {
        use ratatui::{backend::TestBackend, widgets::Paragraph, Terminal};
        let mut terminal = Terminal::new(TestBackend::new(20, 3)).unwrap();
        let frame = terminal
            .draw(|frame| frame.render_widget(Paragraph::new("see docs now"), frame.area()))
            .unwrap();
        let links = vec![("docs".to_string(), "https://example.com".to_string())];
        let escapes = hyperlink_escapes(frame.buffer, &links);
        assert!(escapes.starts_with("\x1b7"));
        assert!(escapes.ends_with("\x1b8"));
        assert!(escapes.contains("\x1b[1;5H"));
        assert!(escapes.contains("\x1b]8;;https://example.com\x1b\\docs\x1b]8;;\x1b\\"));
        let missing = hyperlink_escapes(frame.buffer, &[("absent".to_string(), "u".to_string())]);
        assert_eq!(missing, "\x1b7\x1b8");
    }

    #[test]
    fn link_positions_count_wide_cells_as_one_cell() {
        use ratatui::{backend::TestBackend, widgets::Paragraph, Terminal};
        let mut terminal = Terminal::new(TestBackend::new(20, 2)).unwrap();
        let frame = terminal
            .draw(|frame| frame.render_widget(Paragraph::new("界docs"), frame.area()))
            .unwrap();
        assert_eq!(link_positions(frame.buffer, "docs"), vec![(2, 0)]);
    }

    #[test]
    fn grapheme_index_maps_wrapped_cells_to_byte_offsets() {
        assert_eq!(grapheme_index_at("abcdef", 3, 0, 1), 1);
        assert_eq!(grapheme_index_at("abcdef", 3, 1, 1), 4);
        assert_eq!(grapheme_index_at("ab\ncd", 10, 1, 0), 3);
        assert_eq!(grapheme_index_at("ab", 10, 0, 5), 2);
        assert_eq!(grapheme_index_at("a🙂b", 10, 0, 2), 1);
        assert_eq!(grapheme_index_at("a🙂b", 10, 0, 3), 5);
    }

    #[test]
    fn mouse_drag_inside_the_input_area_selects_by_cells() {
        let mut state = TuiState::default();
        state.paste("hello world");
        state.input_area = Some(ratatui::layout::Rect::new(0, 5, 20, 3));
        state.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 5));
        assert_eq!(state.selection_anchor, Some(0));
        state.handle_mouse(mouse(MouseEventKind::Drag(MouseButton::Left), 7, 5));
        assert_eq!(
            state.selected_range().map(|range| &state.input[range]),
            Some("hello")
        );
        state.handle_mouse(mouse(MouseEventKind::Up(MouseButton::Left), 7, 5));
        assert!(!state.mouse_dragging);

        let mut index = 0;
        state.handle_key_with_history(
            KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE),
            &[],
            &mut index,
        );
        assert_eq!(state.input, " world");
    }

    #[test]
    fn mouse_click_in_a_scrolled_draft_hits_the_row_on_the_screen() {
        let mut state = TuiState::default();
        state.paste("one\ntwo\nthree\nfour");
        state.input_area = Some(ratatui::layout::Rect::new(0, 5, 20, 2));
        state.input_top = 2;
        state.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 5));
        assert_eq!(state.selection_anchor, state.input.find("three"));
    }

    #[test]
    fn mouse_click_outside_the_input_area_does_not_select() {
        let mut state = TuiState::default();
        state.paste("abc");
        state.input_area = Some(ratatui::layout::Rect::new(0, 5, 20, 3));
        state.handle_mouse(mouse(MouseEventKind::Down(MouseButton::Left), 2, 0));
        assert!(state.selection_anchor.is_none());
        assert!(!state.mouse_dragging);
    }

    #[test]
    fn draft_keeps_the_full_text_of_a_collapsed_paste() {
        let mut state = TuiState::default();
        state.paste("a\nb\nc\nd\ne");
        assert!(state.input.starts_with("[["));
        assert_eq!(state.take_draft(), "a\nb\nc\nd\ne");
        assert!(state.paste_tokens.is_empty());
    }

    // -- live screen: reasoning, text and tools in time order ---------------

    fn screen_rows(
        terminal: &mut ratatui::Terminal<ratatui::backend::TestBackend>,
        view: &mut View,
        state: &mut TuiState,
        messages: Option<&[hermes_core::Message]>,
    ) -> Vec<String> {
        let frame = terminal
            .draw(|f| view.render(f, state, messages, "test-model", "session-a", None))
            .unwrap();
        let width = usize::from(frame.buffer.area.width);
        frame
            .buffer
            .content
            .chunks(width)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect()
    }

    fn row_of(rows: &[String], needle: &str) -> usize {
        rows.iter()
            .position(|row| row.contains(needle))
            .unwrap_or_else(|| panic!("`{needle}` is not on the screen:\n{}", rows.join("\n")))
    }

    fn count_rows(rows: &[String], needle: &str) -> usize {
        rows.iter().filter(|row| row.contains(needle)).count()
    }

    fn chunk_event(content: Option<&str>, extra: Option<serde_json::Value>) -> Event {
        Event::StreamChunk(hermes_core::StreamChunk {
            delta: Some(hermes_core::StreamDelta {
                content: content.map(str::to_owned),
                tool_calls: None,
                extra,
            }),
            finish_reason: None,
            usage: None,
        })
    }

    fn text_chunk(text: &str) -> Event {
        chunk_event(Some(text), None)
    }

    fn thinking_chunk(text: &str) -> Event {
        chunk_event(None, Some(serde_json::json!({ "thinking": text })))
    }

    fn tool_start(name: &str, preview: &str) -> Event {
        Event::Tool {
            call_id: format!("call-{name}"),
            name: name.into(),
            arguments: serde_json::Value::Null,
            active: true,
            preview: Some(preview.into()),
        }
    }

    fn tool_result(name: &str, output: &str) -> Event {
        Event::ToolResult {
            call_id: format!("call-{name}"),
            name: name.into(),
            output: output.into(),
            is_error: false,
            elapsed: std::time::Duration::ZERO,
        }
    }

    fn live_screen(events: impl IntoIterator<Item = Event>) -> Vec<String> {
        let mut state = TuiState::default();
        state.processing = true;
        for event in events {
            state.apply_stream_event(event, true);
        }
        let mut view = View::new(&crate::theme::Theme::default_theme());
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 40)).unwrap();
        screen_rows(&mut terminal, &mut view, &mut state, None)
    }

    #[test]
    fn live_screen_draws_text_tool_text_in_time_order() {
        let rows = live_screen([
            text_chunk("first part"),
            tool_start("read_file", "notes.md"),
            tool_result("read_file", "file body"),
            text_chunk("second part"),
        ]);
        let order = [
            row_of(&rows, "first part"),
            row_of(&rows, "notes.md"),
            row_of(&rows, "second part"),
        ];
        assert!(
            order.windows(2).all(|pair| pair[0] < pair[1]),
            "text, tool, text must keep time order, got rows {order:?}:\n{}",
            rows.join("\n")
        );
        // The output of a call stays shut until Enter opens it.
        assert_eq!(count_rows(&rows, "file body"), 0, "{}", rows.join("\n"));
    }

    #[test]
    fn live_screen_draws_reasoning_between_text_blocks_in_time_order() {
        let rows = live_screen([
            text_chunk("intro text"),
            thinking_chunk("weigh the options"),
            text_chunk("after thought"),
        ]);
        let order = [
            row_of(&rows, "intro text"),
            row_of(&rows, "Thinking"),
            row_of(&rows, "after thought"),
        ];
        assert!(
            order.windows(2).all(|pair| pair[0] < pair[1]),
            "reasoning must sit between the two text blocks, got rows {order:?}:\n{}",
            rows.join("\n")
        );
    }

    #[test]
    fn tools_that_complete_in_reverse_order_keep_the_order_they_started() {
        let rows = live_screen([
            tool_start("read_file", "notes.md"),
            tool_start("terminal", "echo hi"),
            tool_result("terminal", "{\"result\":\"hi there\\n[exit code: 1]\"}"),
            tool_result("read_file", "file body"),
        ]);
        let order = [row_of(&rows, "notes.md"), row_of(&rows, "echo hi")];
        assert!(
            order.windows(2).all(|pair| pair[0] < pair[1]),
            "the rows stay in start order, got rows {order:?}:\n{}",
            rows.join("\n")
        );
        // Each result lands on the row of its own call, not on the one finished before it.
        assert!(rows[order[1]].contains("[exit 1]"), "{}", rows.join("\n"));
        assert_eq!(count_rows(&rows, "[exit 1]"), 1, "{}", rows.join("\n"));
    }

    #[test]
    fn transcript_after_the_turn_keeps_the_live_order_and_shows_no_line_twice() {
        use hermes_core::{FunctionCall, Message, ToolCall};
        let mut state = TuiState::default();
        state.processing = true;
        for event in [
            text_chunk("first part"),
            tool_start("read_file", "notes.md"),
            tool_result("read_file", "file body"),
            text_chunk("second part"),
        ] {
            state.apply_stream_event(event, true);
        }
        let mut view = View::new(&crate::theme::Theme::default_theme());
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 40)).unwrap();
        let live = screen_rows(&mut terminal, &mut view, &mut state, None);
        assert_eq!(count_rows(&live, "second part"), 1);

        // The turn ends: the live area is cleared and the transcript takes over.
        state.processing = false;
        state.reset_live_output();
        let call = ToolCall {
            id: "call-1".into(),
            function: FunctionCall {
                name: "read_file".into(),
                arguments: r#"{"path":"notes.md"}"#.into(),
            },
        };
        let messages = [
            Message::user("question"),
            Message::assistant_with_tool_calls(Some("first part".into()), vec![call]),
            Message::tool_result("call-1", "file body"),
            Message::assistant("second part"),
        ];
        let rows = screen_rows(&mut terminal, &mut view, &mut state, Some(&messages));
        let order = [
            row_of(&rows, "first part"),
            row_of(&rows, "notes.md"),
            row_of(&rows, "second part"),
        ];
        assert!(
            order.windows(2).all(|pair| pair[0] < pair[1]),
            "the transcript must keep the live order, got rows {order:?}:\n{}",
            rows.join("\n")
        );
        for needle in ["first part", "notes.md", "second part", "☤ Hermes"] {
            assert_eq!(
                count_rows(&rows, needle),
                1,
                "`{needle}` shown twice:\n{}",
                rows.join("\n")
            );
        }
    }

    #[test]
    fn long_reasoning_loses_its_beginning_and_never_splits_a_letter() {
        // Cyrillic letters take two bytes: a byte cut would land inside a letter.
        let mut state = TuiState::default();
        state.processing = true;
        for _ in 0..100 {
            state.apply_stream_event(thinking_chunk(&"мысль ".repeat(200)), true);
        }
        let mut view = View::new(&crate::theme::Theme::default_theme());
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 40)).unwrap();
        let rows = screen_rows(&mut terminal, &mut view, &mut state, None);
        let header = &rows[row_of(&rows, "Thinking")];
        let tokens: usize = header
            .split('~')
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|number| number.parse().ok())
            .unwrap_or_else(|| panic!("no token count in `{header}`"));
        // 120 000 letters came in; the kept part is at most 80 000 letters (20 000 tokens).
        assert!(
            (15_000..=20_000).contains(&tokens),
            "kept reasoning is {tokens} tokens, want 15 000..=20 000"
        );
    }

    #[test]
    fn status_note_is_on_the_screen_during_the_turn() {
        let rows = live_screen([Event::Message(
            "LLM API retry in 3000ms (attempt 1/3): timeout".into(),
        )]);
        row_of(&rows, "LLM API retry in 3000ms");
    }

    #[test]
    fn reasoning_cap_keeps_the_last_60000_letters_and_cuts_between_letters() {
        // Exactly at the cap: untouched.
        let mut text = "a".repeat(REASONING_CAP_CHARS);
        cap_reasoning(&mut text);
        assert_eq!(text.chars().count(), REASONING_CAP_CHARS);

        // One over: the end stays, the beginning goes.
        let mut text = format!("{}END", "a".repeat(REASONING_CAP_CHARS - 2));
        cap_reasoning(&mut text);
        assert_eq!(text.chars().count(), REASONING_KEEP_CHARS);
        assert!(text.ends_with("aEND"));

        // Two-byte letters: 100 000 bytes are over the byte length of the cap but
        // only 50 000 letters, so nothing is cut; 90 000 letters are cut to 60 000.
        let mut text = "ж".repeat(50_000);
        cap_reasoning(&mut text);
        assert_eq!(text.chars().count(), 50_000);
        let mut text = format!("{}ЫЫ", "ж".repeat(89_998));
        cap_reasoning(&mut text);
        assert_eq!(text.chars().count(), REASONING_KEEP_CHARS);
        assert!(text.ends_with("жЫЫ"));
    }

    #[test]
    fn reasoning_keeps_separate_blocks_between_tools() {
        let mut state = TuiState::default();
        state.apply_stream_event(thinking_chunk("first "), true);
        state.apply_stream_event(thinking_chunk("thought"), true);
        state.apply_stream_event(tool_start("read_file", "notes.md"), true);
        state.apply_stream_event(thinking_chunk("second thought"), true);
        let blocks: Vec<_> = state
            .live
            .iter()
            .map(|segment| match segment {
                LiveSegment::Reasoning(text) => format!("reasoning:{text}"),
                LiveSegment::Text(text) => format!("text:{text}"),
                LiveSegment::Tool(tool) => format!("tool:{}", tool.name),
            })
            .collect();
        assert_eq!(
            blocks,
            [
                "reasoning:first thought",
                "tool:read_file",
                "reasoning:second thought"
            ]
        );
    }

    #[test]
    fn state_starts_with_show_reasoning_from_the_config_and_the_command_flips_it() {
        let display = |show_reasoning| hermes_config::DisplaySettings {
            show_reasoning,
            ..Default::default()
        };
        assert!(TuiState::for_display(&display(true)).show_reasoning);
        let mut state = TuiState::for_display(&display(false));
        assert!(!state.show_reasoning);
        // The default config opens the reasoning, as the reference does.
        assert!(TuiState::for_display(&hermes_config::DisplaySettings::default()).show_reasoning);

        state.processing = true;
        state.apply_stream_event(thinking_chunk("weigh the options"), true);
        let mut view = View::new(&crate::theme::Theme::default_theme());
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 40)).unwrap();
        let rows = screen_rows(&mut terminal, &mut view, &mut state, None);
        row_of(&rows, "Thinking");
        assert_eq!(count_rows(&rows, "weigh the options"), 0);

        state.toggle_reasoning();
        assert!(state.show_reasoning);
        let rows = screen_rows(&mut terminal, &mut view, &mut state, None);
        assert_eq!(count_rows(&rows, "weigh the options"), 1);
    }

    #[test]
    fn a_new_turn_drops_the_status_note_of_the_earlier_turn() {
        let mut state = TuiState::default();
        state.apply_stream_event(Event::Message("LLM API retry in 3000ms".into()), false);
        state.apply_stream_event(text_chunk("old answer"), true);
        state.begin_turn();
        assert!(state.processing);
        assert!(state.status_message.is_empty());
        assert!(state.live.is_empty());
        let mut view = View::new(&crate::theme::Theme::default_theme());
        let mut terminal =
            ratatui::Terminal::new(ratatui::backend::TestBackend::new(100, 40)).unwrap();
        let rows = screen_rows(&mut terminal, &mut view, &mut state, None);
        assert_eq!(count_rows(&rows, "LLM API retry"), 0);
        // A note of the new turn shows at once.
        state.apply_stream_event(Event::Message("new note".into()), true);
        let rows = screen_rows(&mut terminal, &mut view, &mut state, None);
        row_of(&rows, "new note");
    }

    const WAIT_NOTE: &str = "Still waiting for the model…";

    fn wait_note() -> Event {
        Event::Activity(WAIT_NOTE.into())
    }

    #[test]
    fn the_wait_note_shows_before_any_content() {
        let rows = live_screen([wait_note()]);
        row_of(&rows, WAIT_NOTE);
    }

    #[test]
    fn the_wait_note_goes_with_the_first_reasoning_text() {
        let rows = live_screen([wait_note(), thinking_chunk("weigh the options")]);
        assert_eq!(count_rows(&rows, WAIT_NOTE), 0, "{}", rows.join("\n"));
        row_of(&rows, "Thinking");
    }

    #[test]
    fn the_wait_note_goes_with_the_first_answer_text() {
        let rows = live_screen([wait_note(), text_chunk("first words")]);
        assert_eq!(count_rows(&rows, WAIT_NOTE), 0, "{}", rows.join("\n"));
        row_of(&rows, "first words");
    }

    #[test]
    fn the_wait_note_goes_with_a_tool_start() {
        let rows = live_screen([wait_note(), tool_start("read_file", "notes.md")]);
        assert_eq!(count_rows(&rows, WAIT_NOTE), 0, "{}", rows.join("\n"));
        row_of(&rows, "notes.md");
    }

    #[test]
    fn a_message_that_replaced_the_wait_note_stays_after_the_first_text() {
        let rows = live_screen([
            wait_note(),
            Event::Message("LLM API retry in 3000ms".into()),
            text_chunk("first words"),
        ]);
        row_of(&rows, "LLM API retry");
        row_of(&rows, "first words");
    }

    #[test]
    fn a_note_set_by_the_ui_over_the_wait_note_stays_after_the_first_text() {
        let mut state = TuiState::default();
        state.processing = true;
        state.apply_stream_event(wait_note(), true);
        // The key handler writes the status row directly.
        state.status_message = "Interrupting…".into();
        state.apply_stream_event(text_chunk("first words"), true);
        assert_eq!(state.status_message, "Interrupting…");
    }

    #[test]
    fn a_usage_only_chunk_leaves_the_wait_note() {
        let rows = live_screen([
            wait_note(),
            Event::StreamChunk(hermes_core::StreamChunk {
                delta: None,
                finish_reason: None,
                usage: Some(hermes_core::UsageStats {
                    prompt_tokens: 10,
                    ..Default::default()
                }),
            }),
            chunk_event(None, Some(serde_json::json!({ "control": "stream_break" }))),
            text_chunk(""),
        ]);
        row_of(&rows, WAIT_NOTE);
    }

    #[test]
    fn a_new_turn_forgets_the_wait_note_mark() {
        let mut state = TuiState::default();
        state.apply_stream_event(wait_note(), true);
        state.begin_turn();
        // A note with the same text from another source is not the wait note.
        state.apply_stream_event(Event::Message(WAIT_NOTE.into()), true);
        state.apply_stream_event(text_chunk("first words"), true);
        assert_eq!(state.status_message, WAIT_NOTE);
    }

    #[test]
    fn a_tool_that_completes_without_a_result_leaves_the_screen() {
        let rows = live_screen([
            text_chunk("before"),
            tool_start("read_file", "notes.md"),
            Event::Tool {
                call_id: "call-read_file".into(),
                name: "read_file".into(),
                arguments: serde_json::Value::Null,
                active: false,
                preview: None,
            },
        ]);
        row_of(&rows, "before");
        assert_eq!(count_rows(&rows, "notes.md"), 0, "{}", rows.join("\n"));
    }

    fn key_event(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    fn queue_of(state: &TuiState) -> Vec<&str> {
        state.queued_inputs.iter().map(String::as_str).collect()
    }

    #[test]
    fn enter_during_a_turn_queues_at_the_back_and_does_not_interrupt() {
        let mut state = TuiState::default();
        state.queued_inputs = VecDeque::from(["older".to_owned()]);
        assert!(!queue_during_turn(&mut state, "newer".into(), false));
        assert_eq!(queue_of(&state), ["older", "newer"]);
    }

    #[test]
    fn send_now_during_a_turn_queues_at_the_back_and_interrupts() {
        let mut state = TuiState::default();
        state.queued_inputs = VecDeque::from(["older".to_owned(), "oldest".to_owned()]);
        assert!(queue_during_turn(&mut state, "now".into(), true));
        // The draft waits behind the older texts; the next turn takes all of them.
        assert_eq!(queue_of(&state), ["older", "oldest", "now"]);
        assert_eq!(
            state.take_next_queued(),
            Some("older\noldest\nnow".to_owned())
        );
        // A plain draft with an empty queue is the next turn by itself.
        assert!(queue_during_turn(&mut state, "stop it".into(), true));
        assert_eq!(queue_of(&state), ["stop it"]);
    }

    #[test]
    fn send_now_with_a_slash_command_interrupts_only_for_a_waiting_plain_message() {
        let mut state = TuiState::default();
        // No plain message waits: the command goes to the back, the turn runs on.
        assert!(!queue_during_turn(&mut state, "/model qwen".into(), true));
        assert!(!queue_during_turn(&mut state, "  /help".into(), true));
        assert_eq!(queue_of(&state), ["/model qwen", "  /help"]);
        // A plain message waits: the turn is interrupted so that it goes out.
        state.queued_inputs = VecDeque::from(["older".to_owned()]);
        assert!(queue_during_turn(&mut state, "/model qwen".into(), true));
        assert_eq!(queue_of(&state), ["older", "/model qwen"]);
        // Enter never interrupts.
        assert!(!queue_during_turn(&mut state, "more".into(), false));
        assert_eq!(queue_of(&state), ["older", "/model qwen", "more"]);
    }

    #[test]
    fn send_now_with_a_shell_line_interrupts_the_turn() {
        // The old Ctrl+Enter rule: only a text that starts with `/` never interrupts.
        let mut state = TuiState::default();
        assert!(queue_during_turn(&mut state, "!ls".into(), true));
        assert_eq!(queue_of(&state), ["!ls"]);
        // Enter never interrupts.
        assert!(!queue_during_turn(&mut state, "!pwd".into(), false));
    }

    #[test]
    fn the_chord_takes_the_russian_layout() {
        // Ctrl+Ч then Ctrl+Ы are Ctrl+X then Ctrl+S on the Russian layout.
        let mut state = TuiState::default();
        let x = layout_key(key_event(KeyCode::Char('ч'), KeyModifiers::CONTROL));
        let s = layout_key(key_event(KeyCode::Char('ы'), KeyModifiers::CONTROL));
        assert!(control(x, 'x'));
        assert!(state.ctrl_x(|_| Ok(()), "wait"));
        assert_eq!(state.finish_chord(s), Chord::SendNow(None));
    }

    #[test]
    fn the_submit_step_reads_enter_ctrl_enter_and_the_chord() {
        let mut state = TuiState::default();
        let enter = key_event(KeyCode::Enter, KeyModifiers::NONE);
        let ctrl_enter = key_event(KeyCode::Enter, KeyModifiers::CONTROL);
        let shift_enter = key_event(KeyCode::Enter, KeyModifiers::SHIFT);
        let ctrl_s = key_event(KeyCode::Char('s'), KeyModifiers::CONTROL);
        // Enter queues, Ctrl+Enter sends now.
        assert_eq!(submit_request(&state, enter, false), Some(false));
        assert_eq!(submit_request(&state, ctrl_enter, false), Some(true));
        // A new line is no submit.
        assert_eq!(submit_request(&state, shift_enter, false), None);
        // Ctrl+S is a send-now key only as the second key of the chord.
        assert_eq!(submit_request(&state, ctrl_s, false), None);
        assert_eq!(submit_request(&state, ctrl_s, true), Some(true));
        // Through the real chord state.
        assert!(state.ctrl_x(|_| Ok(()), "wait"));
        let chord = state.finish_chord(ctrl_s);
        assert_eq!(
            submit_request(&state, ctrl_s, matches!(chord, Chord::SendNow(_))),
            Some(true)
        );
        // Another key after Ctrl+X ends the wait: Ctrl+S later is no chord.
        assert!(state.ctrl_x(|_| Ok(()), "wait"));
        let chord = state.finish_chord(key_event(KeyCode::Char('a'), KeyModifiers::NONE));
        assert_eq!(
            submit_request(&state, ctrl_s, matches!(chord, Chord::SendNow(_))),
            None
        );
    }

    #[test]
    fn a_turn_start_ends_the_chord_wait() {
        let mut state = TuiState::default();
        assert!(state.ctrl_x(|_| Ok(()), "wait"));
        state.begin_turn();
        assert!(!state.ctrl_x_pending);
        assert!(state.status_message.is_empty());
        // The chord is gone: Ctrl+S is no send-now key.
        assert_eq!(
            state.finish_chord(key_event(KeyCode::Char('s'), KeyModifiers::CONTROL)),
            Chord::None
        );
    }

    #[test]
    fn send_now_on_an_edited_item_returns_it_to_the_front_and_interrupts() {
        // Like Enter on an edit before the queue hints: the front, not the back.
        let mut state = TuiState::default();
        state.queued_inputs = VecDeque::from(["older".to_owned()]);
        assert!(requeue_edited(&mut state, "edited".into(), true));
        assert_eq!(queue_of(&state), ["edited", "older"]);
        // A slash command goes to the front too, and never interrupts.
        assert!(!requeue_edited(&mut state, "/model x".into(), true));
        assert_eq!(queue_of(&state), ["/model x", "edited", "older"]);
        // A shell line interrupts, as the old Ctrl+Enter did.
        assert!(requeue_edited(&mut state, "!ls".into(), true));
        // Enter puts it at the front and never interrupts.
        assert!(!requeue_edited(&mut state, "again".into(), false));
        assert_eq!(
            queue_of(&state),
            ["again", "!ls", "/model x", "edited", "older"]
        );
    }

    #[test]
    fn the_chord_after_ctrl_x_on_an_edited_item_sends_the_edited_text_now() {
        // Ctrl+X deletes the item, Ctrl+S gives the text back and sends it now.
        let mut state = TuiState::default();
        state.queued_inputs = VecDeque::from(["a".to_owned(), "b".to_owned()]);
        state.cycle_queue(1);
        state.input.push_str(" fixed");
        assert!(state.ctrl_x(|_| Ok(()), "wait"));
        assert_eq!(queue_of(&state), ["b"]);
        let Chord::SendNow(Some(text)) =
            state.finish_chord(key_event(KeyCode::Char('s'), KeyModifiers::CONTROL))
        else {
            panic!("Ctrl+S after Ctrl+X on an edit gives the deleted text back");
        };
        assert_eq!(text, "a fixed");
        assert!(requeue_edited(&mut state, text, true));
        assert_eq!(queue_of(&state), ["a fixed", "b"]);
    }

    #[test]
    fn ctrl_enter_on_an_empty_composer_interrupts_only_for_a_waiting_queue() {
        let mut state = TuiState::default();
        // Empty queue: no interrupt, the key does what Enter does.
        assert!(!empty_submit_interrupts(&state, true));
        state.queued_inputs = VecDeque::from(["waiting".to_owned()]);
        assert!(empty_submit_interrupts(&state, true));
        // Enter never interrupts, with or without a queue.
        assert!(!empty_submit_interrupts(&state, false));
        // The queue stays as it is: it continues by itself after the turn.
        assert_eq!(queue_of(&state), ["waiting"]);
    }

    #[test]
    fn ctrl_enter_submits_like_enter_and_shift_enter_does_not() {
        let mut state = TuiState::default();
        state.input = "text".into();
        state.cursor_position = 4;
        let enter = key_event(KeyCode::Enter, KeyModifiers::NONE);
        let ctrl_enter = key_event(KeyCode::Enter, KeyModifiers::CONTROL);
        let shift_enter = key_event(KeyCode::Enter, KeyModifiers::SHIFT);
        assert!(state.is_submit_key(enter));
        assert!(state.is_submit_key(ctrl_enter));
        assert!(!state.is_submit_key(shift_enter));
        assert!(!is_ctrl_enter(enter));
        assert!(is_ctrl_enter(ctrl_enter));
        assert!(!is_ctrl_enter(shift_enter));
        // Outside a turn the loop starts the text as a turn for both keys:
        // the helpers above are only called while a turn runs. Enter never
        // interrupts.
        assert!(!queue_during_turn(&mut state, "text".into(), false));
    }

    #[test]
    fn ctrl_enter_acts_on_an_overlay_as_enter_does() {
        use super::super::overlays::Approval;
        let enter = key_event(KeyCode::Enter, KeyModifiers::NONE);
        let ctrl_enter = key_event(KeyCode::Enter, KeyModifiers::CONTROL);
        let mut plain = Approval::new("run shell command", "ls", true, false);
        let mut with_ctrl = Approval::new("run shell command", "ls", true, false);
        let expected = plain.key(enter);
        assert_eq!(with_ctrl.key(ctrl_enter), expected);
        assert!(matches!(expected, OverlayResult::Pick(_)));
    }

    #[test]
    fn russian_ctrl_c_is_ctrl_c() {
        let russian = key_event(KeyCode::Char('с'), KeyModifiers::CONTROL);
        assert!(!control(russian, 'c'), "the raw key is a Cyrillic letter");
        let translated = layout_key(russian);
        assert!(control(translated, 'c'));
        assert_eq!(translated.modifiers, KeyModifiers::CONTROL);
        // Alt+И (the Russian Alt+B), Ctrl+Shift+С keep their other modifiers.
        let alt = layout_key(key_event(KeyCode::Char('и'), KeyModifiers::ALT));
        assert_eq!(
            (alt.code, alt.modifiers),
            (KeyCode::Char('b'), KeyModifiers::ALT)
        );
        let shifted = layout_key(key_event(
            KeyCode::Char('С'),
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
        ));
        assert_eq!(shifted.code, KeyCode::Char('C'));
        assert_eq!(
            shifted.modifiers,
            KeyModifiers::CONTROL | KeyModifiers::SHIFT
        );
    }

    #[test]
    fn a_cyrillic_letter_without_ctrl_or_alt_is_text() {
        let plain = key_event(KeyCode::Char('с'), KeyModifiers::NONE);
        assert_eq!(layout_key(plain), plain);
        let shifted = key_event(KeyCode::Char('С'), KeyModifiers::SHIFT);
        assert_eq!(layout_key(shifted), shifted);
        let mut state = TuiState::default();
        state.handle_key_with_history(layout_key(plain), &[], &mut 0);
        assert_eq!(state.input, "с");
    }

    #[test]
    fn the_layout_table_covers_33_letters_in_both_cases() {
        assert_eq!(CYRILLIC_KEYS.chars().count(), 66);
        assert_eq!(LATIN_KEYS.chars().count(), 66);
        let mut seen = std::collections::HashSet::new();
        for (cyrillic, latin) in CYRILLIC_KEYS.chars().zip(LATIN_KEYS.chars()) {
            assert!(seen.insert(cyrillic), "{cyrillic} twice");
            let key = layout_key(key_event(KeyCode::Char(cyrillic), KeyModifiers::CONTROL));
            assert_eq!(key.code, KeyCode::Char(latin), "{cyrillic}");
        }
        // Keys that carry punctuation in QWERTY.
        for (cyrillic, latin) in [
            ('х', '['),
            ('ъ', ']'),
            ('ж', ';'),
            ('э', '\''),
            ('б', ','),
            ('ю', '.'),
            ('ё', '`'),
        ] {
            let key = layout_key(key_event(KeyCode::Char(cyrillic), KeyModifiers::ALT));
            assert_eq!(key.code, KeyCode::Char(latin), "{cyrillic}");
        }
        // Latin letters and other keys are not touched.
        for code in [KeyCode::Char('c'), KeyCode::Enter, KeyCode::Char('я')] {
            let key = key_event(code, KeyModifiers::NONE);
            assert_eq!(layout_key(key), key);
        }
    }

    #[test]
    fn ctrl_bracket_is_esc() {
        let key = normalize_key(key_event(KeyCode::Char('['), KeyModifiers::CONTROL));
        assert_eq!(
            (key.code, key.modifiers),
            (KeyCode::Esc, KeyModifiers::NONE)
        );
    }

    #[test]
    fn ctrl_m_submits_and_is_not_ctrl_enter() {
        let mut state = TuiState::default();
        state.input = "text".into();
        state.cursor_position = 4;
        let key = normalize_key(key_event(KeyCode::Char('m'), KeyModifiers::CONTROL));
        assert_eq!(
            (key.code, key.modifiers),
            (KeyCode::Enter, KeyModifiers::NONE)
        );
        assert!(state.is_submit_key(key));
        assert!(!is_ctrl_enter(key), "Ctrl+M must not hand the turn over");
    }

    #[test]
    fn ctrl_i_is_tab() {
        let key = normalize_key(key_event(KeyCode::Char('i'), KeyModifiers::CONTROL));
        assert_eq!(
            (key.code, key.modifiers),
            (KeyCode::Tab, KeyModifiers::NONE)
        );
    }

    #[test]
    fn russian_ctrl_keys_on_the_same_physical_keys_give_the_same_control_keys() {
        // х sits on `[`, ш on `i`, ь on `m`.
        for (cyrillic, code) in [
            ('х', KeyCode::Esc),
            ('ш', KeyCode::Tab),
            ('ь', KeyCode::Enter),
        ] {
            let key = normalize_key(key_event(KeyCode::Char(cyrillic), KeyModifiers::CONTROL));
            assert_eq!((key.code, key.modifiers), (code, KeyModifiers::NONE));
        }
    }

    #[test]
    fn ctrl_shift_ctrl_alt_and_plain_keys_keep_their_meaning() {
        for modifiers in [
            KeyModifiers::CONTROL | KeyModifiers::SHIFT,
            KeyModifiers::CONTROL | KeyModifiers::ALT,
            KeyModifiers::ALT,
            KeyModifiers::NONE,
        ] {
            for letter in ['[', 'i', 'm'] {
                let key = key_event(KeyCode::Char(letter), modifiers);
                assert_eq!(normalize_key(key), key, "{letter} {modifiers:?}");
            }
        }
        // Other Ctrl letters are not control codes the terminal folds away.
        let ctrl_c = key_event(KeyCode::Char('c'), KeyModifiers::CONTROL);
        assert_eq!(normalize_key(ctrl_c), ctrl_c);
    }
}

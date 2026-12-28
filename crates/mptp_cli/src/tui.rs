//! ratatui 交互模式：选择连接目标、组装请求并查看往返报告。
//!
//! 界面顶部的“连接目标”是可直接编辑的目标地址输入框：进入 TUI 时可以不提供
//! `--target`；目标文本一旦变化就立即断开当前连接，并在短暂停顿或按 Enter 后自动建立
//! 新连接。请求表单（方法、位置、请求头、请求体、分块开关）与回复面板放在同一屏；
//! `Ctrl+S` 发送当前表单，发送在 compio 任务里进行，主循环继续绘制并处理按键。
//!
//! # `tui`: ratatui front end with an editable connection target
//!
//! The top field edits the target address. Editing it immediately drops the current
//! connection and reconnects automatically after a short debounce (or immediately on
//! Enter). The form and response pane share one screen.

use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

use ratatui::{
    Frame,
    crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    layout::{Constraint, Direction, Layout},
    style::{Color, Style},
    widgets::{Block, Borders, Paragraph, Wrap},
};

use crate::{
    cli::Method,
    connection::{ClientOptions, Connection, connect_target_with_store},
    cookies_::CookieStore_,
    error::CliError,
    output::{self, OutputFormat},
    protocol::{ExchangeReport, RequestHeader, RequestReport, RequestSpec, ResponseReport},
    target::TargetSpec,
};

/// 目标地址输入停止后等待自动重连的时间。
const K_TARGET_DEBOUNCE_: Duration = Duration::from_millis(500u64);

/// 进入 TUI 时的表单初值。
pub(crate) struct TuiInitial {
    /// 连接目标初值（可为空，进入界面后再填写）。
    pub target_text_: String,
    /// 方法初值。
    pub method_: Method,
    /// 位置初值。
    pub location_: String,
    /// 请求头文本（每行一条 `KEY: VALUE`）。
    pub headers_text_: String,
    /// 请求体文本。
    pub body_text_: String,
    /// 是否分块。
    pub chunked_: bool,
}

/// 表单焦点。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Focus {
    /// 连接目标。
    Target,
    /// 方法。
    Method,
    /// 位置。
    Location,
    /// 请求头。
    Headers,
    /// 请求体。
    Body,
    /// 分块开关。
    Chunked,
}

impl Focus {
    /// 下一个焦点。
    fn next_(self) -> Self {
        match self {
            Focus::Target => Focus::Method,
            Focus::Method => Focus::Location,
            Focus::Location => Focus::Headers,
            Focus::Headers => Focus::Body,
            Focus::Body => Focus::Chunked,
            Focus::Chunked => Focus::Target,
        }
    }

    /// 上一个焦点。
    fn prev_(self) -> Self {
        match self {
            Focus::Target => Focus::Chunked,
            Focus::Method => Focus::Target,
            Focus::Location => Focus::Method,
            Focus::Headers => Focus::Location,
            Focus::Body => Focus::Headers,
            Focus::Chunked => Focus::Body,
        }
    }
}

/// 带 UTF-8 字符边界的多行文本编辑缓冲。
struct TextBuf {
    /// 文本内容。
    text_: String,
    /// 光标字节偏移；始终位于字符边界。
    cursor_: usize,
}

impl TextBuf {
    /// 构造文本缓冲，光标放在末尾。
    fn new_(text: String) -> Self {
        let cursor_ = text.len();
        TextBuf {
            text_: text,
            cursor_,
        }
    }

    /// 在光标处插入字符。
    fn insert_(&mut self, ch: char) {
        self.text_.insert(self.cursor_, ch);
        self.cursor_ += ch.len_utf8();
    }

    /// 删除光标前一个字符。
    fn backspace_(&mut self) {
        let Some((index, _)) = self.text_[..self.cursor_].char_indices().next_back() else {
            return;
        };
        self.text_.remove(index);
        self.cursor_ = index;
    }

    /// 删除光标处字符。
    fn delete_(&mut self) {
        if self.cursor_ < self.text_.len() {
            self.text_.remove(self.cursor_);
        }
    }

    /// 光标左移一个字符。
    fn left_(&mut self) {
        if let Some((index, _)) = self.text_[..self.cursor_].char_indices().next_back() {
            self.cursor_ = index;
        }
    }

    /// 光标右移一个字符。
    fn right_(&mut self) {
        if let Some(ch) = self.text_[self.cursor_..].chars().next() {
            self.cursor_ += ch.len_utf8();
        }
    }

    /// 光标移到当前行首。
    fn home_(&mut self) {
        self.cursor_ = self.text_[..self.cursor_]
            .rfind('\n')
            .map(|index| index + 1usize)
            .unwrap_or(0usize);
    }

    /// 光标移到当前行尾。
    fn end_(&mut self) {
        self.cursor_ = self.text_[self.cursor_..]
            .find('\n')
            .map(|index| self.cursor_ + index)
            .unwrap_or(self.text_.len());
    }

    /// 当前光标所在行的字节区间 `(start, end)`，不含换行符。
    fn line_bounds_(&self) -> (usize, usize) {
        let start = self.text_[..self.cursor_]
            .rfind('\n')
            .map(|index| index + 1usize)
            .unwrap_or(0usize);
        let end = self.text_[self.cursor_..]
            .find('\n')
            .map(|index| self.cursor_ + index)
            .unwrap_or(self.text_.len());
        (start, end)
    }

    /// 把「行内字符列」换算成该行内的字节偏移。
    fn byte_for_column_(start: usize, end: usize, column: usize, text: &str) -> usize {
        let mut byte = start;
        for (count, ch) in text[start..end].chars().enumerate() {
            if count == column {
                return byte;
            }
            byte += ch.len_utf8();
        }
        end
    }

    /// 光标上移一行，尽量保持字符列。
    fn up_(&mut self) {
        let (start, _) = self.line_bounds_();
        if start == 0usize {
            return;
        }
        let prev_end = start - 1usize;
        let prev_start = self.text_[..prev_end]
            .rfind('\n')
            .map(|index| index + 1usize)
            .unwrap_or(0usize);
        let column = self.text_[start..self.cursor_].chars().count();
        self.cursor_ = Self::byte_for_column_(prev_start, prev_end, column, &self.text_);
    }

    /// 光标下移一行，尽量保持字符列。
    fn down_(&mut self) {
        let (start, end) = self.line_bounds_();
        if end >= self.text_.len() {
            return;
        }
        let next_start = end + 1usize;
        let next_end = self.text_[next_start..]
            .find('\n')
            .map(|index| next_start + index)
            .unwrap_or(self.text_.len());
        let column = self.text_[start..self.cursor_].chars().count();
        self.cursor_ = Self::byte_for_column_(next_start, next_end, column, &self.text_);
    }

    /// 返回用于绘制的文本；显示光标时在当前位置插入 `▏`。
    fn display_(&self, show_cursor: bool) -> String {
        if !show_cursor {
            return self.text_.clone();
        }
        let mut out = String::with_capacity(self.text_.len() + 4usize);
        out.push_str(&self.text_[..self.cursor_]);
        out.push('▏');
        out.push_str(&self.text_[self.cursor_..]);
        out
    }
}

/// 后台请求任务返回给 TUI 的结果。
struct TuiResult {
    /// 请求发起时的请求代次；目标变化后旧结果会被忽略。
    generation_: u64,
    /// 请求时的目标展示文本。
    target_: String,
    /// 发送时的请求报告。
    request_: RequestReport,
    /// 回复或错误。
    response_: Result<ResponseReport, CliError>,
    /// 耗时（毫秒）。
    elapsed_ms_: u64,
}

/// 后台连接任务返回给 TUI 的结果。
struct ConnectResult {
    /// 发起连接时的连接代次；目标再次变化后旧结果会被忽略。
    generation_: u64,
    /// 目标展示文本。
    target_: String,
    /// 新连接或连接错误。
    result_: Result<Connection, CliError>,
}

/// TUI 的全部可变状态。
struct TuiState {
    /// 连接目标输入框。
    target_: TextBuf,
    /// 当前正在连接或已连接目标的展示文本。
    current_target_: String,
    /// 当前正在连接或已连接目标的输入文本。
    committed_target_: String,
    /// 当前连接；未连接或连接中为 `None`。
    connection_: Option<Connection>,
    /// 是否正在后台连接目标。
    connecting_: bool,
    /// 连接代次；每次断开/重连自增，用于忽略旧连接结果。
    connection_generation_: u64,
    /// 后台连接任务结果发送端。
    connect_tx_: mpsc::Sender<ConnectResult>,
    /// 后台连接任务结果接收端。
    connect_rx_: mpsc::Receiver<ConnectResult>,
    /// 目标文本已改动、等待防抖重连。
    target_dirty_: bool,
    /// 目标文本最近一次改动时间。
    target_changed_at_: Option<Instant>,
    /// 输出格式。
    format_: OutputFormat,
    /// 单次请求超时。
    timeout_: Option<Duration>,
    /// 连接级客户端选项（cookie、自动登录与自动头规则）。
    client_options_: ClientOptions,
    /// 跨重连共享的内存 cookie 存储。
    cookie_store_: CookieStore_,
    /// 当前方法。
    method_: Method,
    /// 位置输入。
    location_: TextBuf,
    /// 请求头输入（每行一条）。
    headers_: TextBuf,
    /// 请求体输入。
    body_: TextBuf,
    /// 分块开关。
    chunked_: bool,
    /// 当前焦点。
    focus_: Focus,
    /// 是否有后台请求正在运行。
    pending_: bool,
    /// 当前请求代次；目标变化时自增以忽略旧请求结果。
    request_generation_: u64,
    /// 回复面板文本。
    response_text_: String,
    /// 回复面板滚动行数。
    response_scroll_: u16,
    /// 底部状态文本；空时显示按键提示。
    status_: String,
    /// 后台任务结果发送端。
    result_tx_: mpsc::Sender<TuiResult>,
    /// 主循环结果接收端。
    result_rx_: mpsc::Receiver<TuiResult>,
}

impl TuiState {
    /// 由进入参数构造状态。
    fn new_(
        initial: TuiInitial,
        format: OutputFormat,
        timeout: Option<Duration>,
        client_options: ClientOptions,
        cookie_store: CookieStore_,
    ) -> Self {
        let (result_tx_, result_rx_) = mpsc::channel();
        let (connect_tx_, connect_rx_) = mpsc::channel();
        TuiState {
            target_: TextBuf::new_(initial.target_text_),
            current_target_: String::new(),
            committed_target_: String::new(),
            connection_: None,
            connecting_: false,
            connection_generation_: 0u64,
            connect_tx_,
            connect_rx_,
            target_dirty_: false,
            target_changed_at_: None,
            format_: format,
            timeout_: timeout,
            client_options_: client_options,
            cookie_store_: cookie_store,
            method_: initial.method_,
            location_: TextBuf::new_(initial.location_),
            headers_: TextBuf::new_(initial.headers_text_),
            body_: TextBuf::new_(initial.body_text_),
            chunked_: initial.chunked_,
            focus_: Focus::Target,
            pending_: false,
            request_generation_: 0u64,
            response_text_
                : "尚未连接。请在“连接目标”中填写 URI，按 Enter 立即连接；\n停止输入片刻后也会自动连接。"
                    .to_string(),
            response_scroll_: 0u16,
            status_: String::new(),
            result_tx_,
            result_rx_,
        }
    }

    /// 把当前表单快照为请求；不合法时返回可显示的 `Usage` 错误。
    fn snapshot_request_(&self) -> Result<RequestSpec, CliError> {
        request_from_form_(
            self.method_,
            &self.location_.text_,
            &self.headers_.text_,
            &self.body_.text_,
            self.chunked_,
        )
    }
}

/// 从表单字段构造并校验请求。
fn request_from_form_(
    method: Method,
    location: &str,
    headers_text: &str,
    body_text: &str,
    chunked: bool,
) -> Result<RequestSpec, CliError> {
    let location = location.trim().to_string();
    let mut headers = Vec::new();
    for line in headers_text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        headers.push(RequestHeader::parse(line)?);
    }
    let body = if body_text.is_empty() {
        None
    } else {
        Some(body_text.as_bytes().to_vec())
    };
    let request = RequestSpec {
        method,
        location,
        headers,
        body,
        chunked,
    };
    request.validate()?;
    Ok(request)
}

/// 断开当前连接，并让进行中的连接/请求结果失效。
fn disconnect_(state: &mut TuiState) {
    state.connection_ = None;
    state.connecting_ = false;
    state.connection_generation_ = state.connection_generation_.wrapping_add(1);
    state.request_generation_ = state.request_generation_.wrapping_add(1);
    state.pending_ = false;
    state.current_target_.clear();
    state.committed_target_.clear();
}

/// 目标输入框内容变化：立即断开旧连接，并安排防抖重连。
fn mark_target_edited_(state: &mut TuiState) {
    let had_connection = state.connection_.is_some() || state.connecting_;
    disconnect_(state);
    state.target_dirty_ = true;
    state.target_changed_at_ = Some(Instant::now());
    state.response_text_ = "目标地址已修改，已断开旧连接；等待自动重连…".to_string();
    state.response_scroll_ = 0u16;
    state.status_ = if had_connection {
        "目标地址已修改：旧连接已断开，停止输入片刻后自动重连（Enter 立即连接）".to_string()
    } else {
        "目标地址已修改：停止输入片刻后自动连接（Enter 立即连接）".to_string()
    };
}

/// 提交目标输入：断开旧连接并按需发起新连接。
fn commit_target_(state: &mut TuiState, force: bool) {
    state.target_dirty_ = false;
    state.target_changed_at_ = None;
    let text = state.target_.text_.trim().to_string();
    if !force
        && text == state.committed_target_
        && (state.connection_.is_some() || state.connecting_)
    {
        return;
    }
    disconnect_(state);
    if text.is_empty() {
        state.status_ =
            "尚未连接：请在“连接目标”中填写 URI（例如 tcp://127.0.0.1:9000）".to_string();
        state.response_text_ = "尚未连接。请在“连接目标”中填写目标地址。".to_string();
        state.response_scroll_ = 0u16;
        return;
    }
    match TargetSpec::parse(&text) {
        Ok(target) => {
            let display = target.display();
            let generation = state.connection_generation_;
            state.committed_target_ = text;
            state.current_target_ = display.clone();
            state.connecting_ = true;
            state.status_ = format!("正在连接 {display}…");
            state.response_text_ = format!("正在连接 {display}…");
            state.response_scroll_ = 0u16;
            let sender = state.connect_tx_.clone();
            let client_options = state.client_options_.clone();
            let cookie_store = state.cookie_store_.clone();
            compio::runtime::spawn(async move {
                let result_ =
                    connect_target_with_store(&target, &client_options, cookie_store).await;
                let _ = sender.send(ConnectResult {
                    generation_: generation,
                    target_: display,
                    result_,
                });
            })
            .detach();
        }
        Err(error) => {
            state.committed_target_ = text;
            state.current_target_.clear();
            state.connecting_ = false;
            state.status_ = format!("目标地址错误：{error}");
            state.response_text_ = format!("目标地址错误：{error}");
            state.response_scroll_ = 0u16;
        }
    }
}

/// 把后台连接结果合并进界面状态；过期代次的结果直接丢弃。
fn apply_connect_result_(state: &mut TuiState, result: ConnectResult) {
    let ConnectResult {
        generation_,
        target_,
        result_,
    } = result;
    if generation_ != state.connection_generation_ {
        return;
    }
    state.connecting_ = false;
    match result_ {
        Ok(connection) => {
            state.connection_ = Some(connection);
            state.status_ = format!("已连接 {target_}");
            state.response_text_ = format!("已连接 {target_}。\n尚未发送请求。");
            state.response_scroll_ = 0u16;
        }
        Err(error) => {
            state.connection_ = None;
            state.status_ = format!("连接失败：{error}");
            state.response_text_ = format!("连接 {target_} 失败：\n{error}");
            state.response_scroll_ = 0u16;
        }
    }
}

/// 目标输入停止片刻后自动提交并重连。
fn maybe_reconnect_(state: &mut TuiState) {
    if !state.target_dirty_ {
        return;
    }
    let Some(changed_at) = state.target_changed_at_ else {
        state.target_dirty_ = false;
        return;
    };
    if changed_at.elapsed() >= K_TARGET_DEBOUNCE_ {
        commit_target_(state, false);
    }
}

/// 启动一次后台请求；发送在 compio 任务里运行，结果经 channel 回到主循环。
fn start_request_(state: &mut TuiState) {
    if state.pending_ {
        state.status_ = "上一次请求仍在发送中，请稍候…".to_string();
        return;
    }
    let Some(connection) = state.connection_.clone() else {
        state.status_ = if state.connecting_ {
            "正在连接目标，请稍候…".to_string()
        } else if state.target_dirty_ {
            "目标地址已修改，正在等待自动重连…".to_string()
        } else {
            "尚未连接：请在“连接目标”中填写 URI（Enter 立即连接）".to_string()
        };
        return;
    };
    let request = match state.snapshot_request_() {
        Ok(request) => request,
        Err(error) => {
            state.status_ = error.to_string();
            return;
        }
    };
    let request_report = connection.effective_request(&request).to_report();
    state.pending_ = true;
    state.request_generation_ = state.request_generation_.wrapping_add(1);
    let generation_ = state.request_generation_;
    let target_ = state.current_target_.clone();
    state.status_ = "发送中…".to_string();
    state.response_text_ = "发送中…".to_string();
    state.response_scroll_ = 0u16;
    let timeout = state.timeout_;
    let sender = state.result_tx_.clone();
    compio::runtime::spawn(async move {
        let started = Instant::now();
        let response = connection.send_request(&request, timeout).await;
        let elapsed_ms_ = started.elapsed().as_millis() as u64;
        let _ = sender.send(TuiResult {
            generation_,
            target_,
            request_: request_report,
            response_: response,
            elapsed_ms_,
        });
    })
    .detach();
}

/// 把后台请求结果合并进界面状态；过期代次的结果直接丢弃。
fn apply_result_(state: &mut TuiState, result: TuiResult) {
    let TuiResult {
        generation_,
        target_,
        request_,
        response_,
        elapsed_ms_,
    } = result;
    if generation_ != state.request_generation_ {
        return;
    }
    state.pending_ = false;
    let (response, error_text) = match response_ {
        Ok(response) => (Some(response), None),
        Err(error) => (None, Some(error.to_string())),
    };
    let report = ExchangeReport {
        target: target_,
        elapsed_ms: elapsed_ms_,
        request: request_,
        response,
        error: error_text.clone(),
    };
    state.response_text_ = match state.format_ {
        OutputFormat::Json => {
            output::render_json(&report).unwrap_or_else(|error| format!("JSON 渲染失败：{error}"))
        }
        OutputFormat::Text | OutputFormat::Raw => output::render_text(&report),
    };
    state.response_scroll_ = 0u16;
    state.status_ = if let Some(error) = error_text {
        format!("请求失败：{error}")
    } else if let Some(response) = &report.response {
        format!("收到回复：{} {}", response.status, response.status_text)
    } else {
        String::new()
    };
}

/// 处理一个 crossterm 事件；返回 `true` 表示退出界面。
fn handle_event_(state: &mut TuiState, event: Event) -> bool {
    match event {
        Event::Key(key) => handle_key_(state, key),
        _ => false,
    }
}

/// 处理按键事件；返回 `true` 表示退出界面。
fn handle_key_(state: &mut TuiState, key: KeyEvent) -> bool {
    if key.kind != KeyEventKind::Press {
        return false;
    }
    let control = key.modifiers.contains(KeyModifiers::CONTROL);
    if control {
        match key.code {
            KeyCode::Char('q') | KeyCode::Char('c') => return true,
            KeyCode::Char('s') => {
                start_request_(state);
                return false;
            }
            KeyCode::Char('t') => {
                state.chunked_ = !state.chunked_;
                return false;
            }
            _ => return false,
        }
    }
    match key.code {
        KeyCode::Esc => return true,
        KeyCode::Tab => {
            if state.focus_ == Focus::Target && state.target_dirty_ {
                commit_target_(state, false);
            }
            state.focus_ = state.focus_.next_();
            return false;
        }
        KeyCode::BackTab => {
            if state.focus_ == Focus::Target && state.target_dirty_ {
                commit_target_(state, false);
            }
            state.focus_ = state.focus_.prev_();
            return false;
        }
        KeyCode::PageUp => {
            state.response_scroll_ = state.response_scroll_.saturating_sub(5u16);
            return false;
        }
        KeyCode::PageDown => {
            let max = state.response_text_.lines().count().saturating_sub(1) as u16;
            state.response_scroll_ = state.response_scroll_.saturating_add(5u16).min(max);
            return false;
        }
        _ => {}
    }
    match state.focus_ {
        Focus::Target => match key.code {
            KeyCode::Enter => commit_target_(state, true),
            _ => {
                let before = state.target_.text_.clone();
                handle_text_key_(&mut state.target_, key, false);
                if state.target_.text_ != before {
                    mark_target_edited_(state);
                }
            }
        },
        Focus::Method => match key.code {
            KeyCode::Left => state.method_ = state.method_.prev(),
            KeyCode::Right | KeyCode::Char(' ') => state.method_ = state.method_.next(),
            _ => {}
        },
        Focus::Chunked => {
            if matches!(key.code, KeyCode::Char(' ')) {
                state.chunked_ = !state.chunked_;
            }
        }
        Focus::Location => {
            handle_text_key_(&mut state.location_, key, false);
        }
        Focus::Headers => {
            handle_text_key_(&mut state.headers_, key, true);
        }
        Focus::Body => {
            handle_text_key_(&mut state.body_, key, true);
        }
    }
    false
}

/// 把按键应用到文本缓冲；`allow_newline` 控制是否允许插入换行。
fn handle_text_key_(buffer: &mut TextBuf, key: KeyEvent, allow_newline: bool) {
    match key.code {
        KeyCode::Char(ch) => buffer.insert_(ch),
        KeyCode::Enter if allow_newline => buffer.insert_('\n'),
        KeyCode::Backspace => buffer.backspace_(),
        KeyCode::Delete => buffer.delete_(),
        KeyCode::Left => buffer.left_(),
        KeyCode::Right => buffer.right_(),
        KeyCode::Up => buffer.up_(),
        KeyCode::Down => buffer.down_(),
        KeyCode::Home => buffer.home_(),
        KeyCode::End => buffer.end_(),
        _ => {}
    }
}

/// 构造一个带焦点高亮边框的字段块。
fn field_block_(title: &'static str, focused: bool) -> Block<'static> {
    Block::default()
        .borders(Borders::ALL)
        .title(title)
        .border_style(Style::default().fg(if focused {
            Color::Yellow
        } else {
            Color::DarkGray
        }))
}

/// 绘制整个界面。
fn draw_(frame: &mut Frame, state: &TuiState) {
    let area = frame.area();
    let outer = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Min(0),
            Constraint::Length(1),
        ])
        .split(area);
    let header = format!(
        " MPTP CLI | 目标: {} | 格式: {} | {}",
        if state.current_target_.is_empty() {
            "(未设置)"
        } else {
            state.current_target_.as_str()
        },
        match state.format_ {
            OutputFormat::Text => "text",
            OutputFormat::Json => "json",
            OutputFormat::Raw => "raw",
        },
        if state.connecting_ {
            "连接中…"
        } else if state.pending_ {
            "发送中…"
        } else if state.connection_.is_some() {
            "已连接"
        } else {
            "未连接"
        }
    );
    frame.render_widget(
        Paragraph::new(header).style(Style::default().fg(Color::Cyan)),
        outer[0],
    );

    let main = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
        .split(outer[1]);
    let fields = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Length(3),
            Constraint::Min(4),
            Constraint::Min(4),
            Constraint::Length(1),
        ])
        .split(main[0]);

    frame.render_widget(
        Paragraph::new(state.target_.display_(state.focus_ == Focus::Target))
            .block(field_block_(
                "连接目标 (改动后自动重连；Enter 立即连接)",
                state.focus_ == Focus::Target,
            ))
            .wrap(Wrap { trim: false }),
        fields[0],
    );
    let method_text = format!("◀ {} ▶", state.method_.as_str());
    frame.render_widget(
        Paragraph::new(method_text).block(field_block_(
            "方法 (←/→ 切换)",
            state.focus_ == Focus::Method,
        )),
        fields[1],
    );
    frame.render_widget(
        Paragraph::new(state.location_.display_(state.focus_ == Focus::Location))
            .block(field_block_("位置", state.focus_ == Focus::Location))
            .wrap(Wrap { trim: false }),
        fields[2],
    );
    frame.render_widget(
        Paragraph::new(state.headers_.display_(state.focus_ == Focus::Headers))
            .block(field_block_(
                "请求头 (每行一条 KEY: VALUE)",
                state.focus_ == Focus::Headers,
            ))
            .wrap(Wrap { trim: false }),
        fields[3],
    );
    frame.render_widget(
        Paragraph::new(state.body_.display_(state.focus_ == Focus::Body))
            .block(field_block_(
                "请求体 (UTF-8 文本)",
                state.focus_ == Focus::Body,
            ))
            .wrap(Wrap { trim: false }),
        fields[4],
    );
    let chunked_text = format!(
        "[{}] 分块传输（Ctrl+T 切换）",
        if state.chunked_ { "x" } else { " " }
    );
    let chunked_style = if state.focus_ == Focus::Chunked {
        Style::default().fg(Color::Yellow)
    } else {
        Style::default()
    };
    frame.render_widget(Paragraph::new(chunked_text).style(chunked_style), fields[5]);

    frame.render_widget(
        Paragraph::new(state.response_text_.clone())
            .block(Block::default().borders(Borders::ALL).title(" 回复 "))
            .wrap(Wrap { trim: false })
            .scroll((state.response_scroll_, 0u16)),
        main[1],
    );

    let footer = if state.status_.is_empty() {
        "Tab/Shift+Tab: 切换 | 目标改动自动重连 (Enter 立即) | Ctrl+S: 发送 | Ctrl+T: 分块 | Ctrl+Q/Esc: 退出 | PgUp/PgDn: 滚动回复"
            .to_string()
    } else {
        state.status_.clone()
    };
    frame.render_widget(
        Paragraph::new(footer).style(Style::default().fg(Color::DarkGray)),
        outer[2],
    );
}

/// 进入 TUI 主循环；退出或出错时由调用者恢复终端。
async fn run_loop_(
    terminal: &mut ratatui::DefaultTerminal,
    state: &mut TuiState,
) -> Result<(), CliError> {
    loop {
        terminal
            .draw(|frame| draw_(frame, state))
            .map_err(|error| CliError::Tui(error.to_string()))?;
        let mut quit = false;
        while event::poll(Duration::ZERO).map_err(|error| CliError::Tui(error.to_string()))? {
            let event = event::read().map_err(|error| CliError::Tui(error.to_string()))?;
            if handle_event_(state, event) {
                quit = true;
                break;
            }
        }
        while let Ok(result) = state.result_rx_.try_recv() {
            apply_result_(state, result);
        }
        while let Ok(result) = state.connect_rx_.try_recv() {
            apply_connect_result_(state, result);
        }
        maybe_reconnect_(state);
        if quit {
            return Ok(());
        }
        compio::time::sleep(Duration::from_millis(30u64)).await;
    }
}

/// 运行交互界面；目标可以在进入时提供，也可以进入后在连接目标框中填写。
pub(crate) async fn run_tui_(
    initial: TuiInitial,
    format: OutputFormat,
    timeout: Option<Duration>,
    client_options: ClientOptions,
) -> Result<(), CliError> {
    let cookie_store = CookieStore_::new_();
    if let Some(path) = &client_options.cookie {
        cookie_store.load_(path).await?;
    }
    let mut state = TuiState::new_(initial, format, timeout, client_options, cookie_store);
    let mut terminal =
        ratatui::try_init().map_err(|error| CliError::Tui(format!("初始化终端失败：{error}")))?;
    if !state.target_.text_.trim().is_empty() {
        commit_target_(&mut state, false);
    }
    let result = run_loop_(&mut terminal, &mut state).await;
    ratatui::restore();
    result
}

#[cfg(test)]
mod tests_ {
    use super::*;

    /// 测试 Tab 焦点循环能回到连接目标栏。
    /// Test that the Tab focus cycle returns to the connection-target field.
    ///
    /// - 手段：从目标栏连续调用 `next_` 遍历全部字段并检查双向边界。
    /// - 判断：经过方法、位置、请求头、请求体、分块后第 6 次回到目标栏；`prev_` 也闭合。
    ///
    /// - Means: call `next_` repeatedly from the target field and check both directions.
    /// - Verdict: after method/location/headers/body/chunked the sixth step returns to
    ///   target, and `prev_` closes the cycle as well.
    #[test]
    fn focus_cycle_returns_to_target_() {
        let mut focus = Focus::Target;
        for _ in 0..5 {
            focus = focus.next_();
            assert_ne!(focus, Focus::Target);
        }
        assert_eq!(focus.next_(), Focus::Target);
        assert_eq!(Focus::Target.prev_(), Focus::Chunked);
        assert_eq!(Focus::Chunked.next_(), Focus::Target);
    }

    /// 测试 TUI 初始状态可无目标进入，焦点默认在连接目标框。
    /// Test that the TUI can open without a target and starts focused on the target field.
    ///
    /// - 手段：用空目标构造 `TuiState`，检查目标文本、焦点和连接字段。
    /// - 判断：目标为空、焦点在 Target、没有连接也不在连接中。
    ///
    /// - Means: build `TuiState` with an empty target and inspect its fields.
    /// - Verdict: target is empty, focus is Target, and no connection is active.
    #[test]
    fn tui_state_starts_without_target_() {
        let initial = TuiInitial {
            target_text_: String::new(),
            method_: Method::Call,
            location_: "/echo".to_string(),
            headers_text_: String::new(),
            body_text_: String::new(),
            chunked_: false,
        };
        let state = TuiState::new_(
            initial,
            OutputFormat::Text,
            None,
            ClientOptions::default(),
            crate::cookies_::CookieStore_::new_(),
        );
        assert_eq!(state.target_.text_, "");
        assert_eq!(state.focus_, Focus::Target);
        assert!(state.connection_.is_none());
        assert!(!state.connecting_);
        assert!(!state.target_dirty_);
    }

    /// 测试编辑目标会立即断开连接并使旧请求/连接代次失效。
    /// Test that editing the target disconnects immediately and invalidates old
    /// request/connection generations.
    ///
    /// - 手段：在模拟连接中与待发请求的状态上调用 `mark_target_edited_`。
    /// - 判断：连接与请求状态清空、两个代次各自递增、目标进入待重连状态。
    ///
    /// - Means: call `mark_target_edited_` on state holding a simulated connection and
    ///   pending request.
    /// - Verdict: connection and pending state clear, both generations advance and the
    ///   target becomes dirty.
    #[test]
    fn editing_target_disconnects_and_invalidates_() {
        let initial = TuiInitial {
            target_text_: "tcp://127.0.0.1:1".to_string(),
            method_: Method::Call,
            location_: "/echo".to_string(),
            headers_text_: String::new(),
            body_text_: String::new(),
            chunked_: false,
        };
        let mut state = TuiState::new_(
            initial,
            OutputFormat::Text,
            None,
            ClientOptions::default(),
            crate::cookies_::CookieStore_::new_(),
        );
        state.connecting_ = true;
        state.pending_ = true;
        state.current_target_ = "tcp://127.0.0.1:1".to_string();
        state.committed_target_ = "tcp://127.0.0.1:1".to_string();
        let connection_generation = state.connection_generation_;
        let request_generation = state.request_generation_;

        mark_target_edited_(&mut state);

        assert!(state.target_dirty_);
        assert!(!state.connecting_);
        assert!(!state.pending_);
        assert!(state.connection_.is_none());
        assert!(state.current_target_.is_empty());
        assert_eq!(state.connection_generation_, connection_generation + 1);
        assert_eq!(state.request_generation_, request_generation + 1);
        assert!(state.status_.contains("目标地址已修改"));
    }

    /// 测试非法目标地址会停在未连接状态并显示错误。
    /// Test that an invalid target leaves the UI disconnected and shows an error.
    ///
    /// - 手段：构造状态后把目标改为非法 URI 并调用 `commit_target_`。
    /// - 判断：没有连接、未在连接中，状态与回复面板都包含目标地址错误。
    ///
    /// - Means: set the target to an invalid URI and call `commit_target_`.
    /// - Verdict: no connection is active and both status and response pane report the
    ///   target error.
    #[test]
    fn invalid_target_shows_error_() {
        let initial = TuiInitial {
            target_text_: String::new(),
            method_: Method::Call,
            location_: "/echo".to_string(),
            headers_text_: String::new(),
            body_text_: String::new(),
            chunked_: false,
        };
        let mut state = TuiState::new_(
            initial,
            OutputFormat::Text,
            None,
            ClientOptions::default(),
            crate::cookies_::CookieStore_::new_(),
        );
        state.target_.text_ = "not-a-target-uri".to_string();
        commit_target_(&mut state, true);
        assert!(state.connection_.is_none());
        assert!(!state.connecting_);
        assert!(state.status_.contains("目标地址错误"));
        assert!(state.response_text_.contains("目标地址错误"));
    }

    /// 测试多行编辑缓冲的光标移动、插入与删除。
    /// Test cursor movement, insertion and deletion in the multiline buffer.
    ///
    /// - 手段：输入文本、换行、左右移动、退格与上下移动，并检查删除当前位置。
    /// - 判断：文本内容与光标位置符合预期，上下移动保持字符列。
    ///
    /// - Means: insert text/newline, move left/right/up/down, backspace and delete.
    /// - Verdict: text and cursor positions match expectations while up/down keep columns.
    #[test]
    fn text_buffer_editing_() {
        let mut buffer = TextBuf::new_(String::new());
        for ch in "ab".chars() {
            buffer.insert_(ch);
        }
        assert_eq!(buffer.text_, "ab");
        buffer.insert_('\n');
        for ch in "cd".chars() {
            buffer.insert_(ch);
        }
        assert_eq!(buffer.text_, "ab\ncd");
        buffer.up_();
        assert_eq!(buffer.cursor_, 2usize);
        buffer.down_();
        assert_eq!(buffer.cursor_, 5usize);
        buffer.left_();
        buffer.backspace_();
        assert_eq!(buffer.text_, "ab\nd");
        buffer.delete_();
        assert_eq!(buffer.text_, "ab\n");
        buffer.insert_('x');
        assert_eq!(buffer.text_, "ab\nx");
        assert_eq!(buffer.display_(true), "ab\nx▏");
    }

    /// 测试从表单构造请求：忽略空行、拒绝非法头与空位置。
    /// Test request construction from the form: skip blank lines, reject bad headers and
    /// empty locations.
    ///
    /// - 手段：用带空行和混合头的文本构造请求，再分别传入非法头与空位置。
    /// - 判断：合法表单得到正确方法/位置/头/体；错误表单返回 `Usage`。
    ///
    /// - Means: build from text with blank lines and mixed headers, then invalid inputs.
    /// - Verdict: the valid form yields the expected request and failures yield `Usage`.
    #[test]
    fn form_request_construction_() {
        let request = request_from_form_(
            Method::Post,
            " /items ",
            "\nBody_Size: num:4\n\nx-trace: 1\n",
            "data",
            false,
        )
        .expect("表单请求应合法");
        assert_eq!(request.method, Method::Post);
        assert_eq!(request.location, "/items");
        assert_eq!(request.headers.len(), 2usize);
        assert_eq!(request.body.as_deref(), Some(b"data".as_slice()));
        assert!(matches!(
            request_from_form_(Method::Call, "/", "bad-header", "", false),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            request_from_form_(Method::Call, "   ", "", "", false),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            request_from_form_(Method::Call, "/", "", "", true),
            Err(CliError::Usage(_))
        ));
    }
}

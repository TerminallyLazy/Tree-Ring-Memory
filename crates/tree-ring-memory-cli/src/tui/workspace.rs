//! Focused views use the whole terminal, including on narrow screens.
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::text::Line;
use ratatui::widgets::{List, ListItem, Paragraph};
use ratatui::Frame;

use super::app::{App, AppMode};
use super::input::command_help;
use super::render::{
    render_detail, render_evidence_detail, render_evidence_list, render_exploded, render_footer,
    render_header, render_results, viewport_start, wrap_preview_text,
};
use super::theme;

pub(super) fn render_workspace(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let regions = Layout::vertical([
        Constraint::Length(if area.height >= 20 && area.width >= 72 {
            3
        } else {
            0
        }),
        Constraint::Min(1),
        Constraint::Length(3),
    ])
    .split(area);
    if regions[0].height > 0 {
        render_header(frame, regions[0], app);
    }
    let body = regions[1];
    match app.mode {
        AppMode::Integrations => render_integrations(frame, body, app),
        AppMode::Exploded => render_exploded(frame, body, app),
        AppMode::Help => {
            let help = format!("s  Search    Enter  Inspect    d  Integrations    Esc  Back\nUp/Down or j/k  Select    Tab  Next ring    q  Quit\ni  Toggle sensitive records    u  Toggle history\n\nType / followed by a command\n\n{}", command_help());
            render_reader(frame, body, app, "Keyboard and commands", &help);
        }
        AppMode::Detail => {
            if let Some(m) = app.selected_memory() {
                let mut text = format!("{}\n\n{}  /  {}  /  {}\nProject     {}\nScope       {}\nSource      {} {}\nCreated     {}\nConfidence  {:.2}    Salience  {:.2}\nID          {}",
                    m.summary, m.ring, m.event_type, m.sensitivity, m.project.as_deref().unwrap_or("Unassigned"),
                    m.scope, m.source.source_type, m.source.ref_, m.created_at, m.confidence, m.salience, m.id);
                if let Some(owner) = m.scope_owner() {
                    text.push_str(&format!("\nOwner       {owner}"));
                }
                if let Some(expiry) = &m.expires_at {
                    text.push_str(&format!("\nExpires     {expiry}"));
                }
                if let Some(new) = &m.superseded_by {
                    text.push_str(&format!("\nReplaced by {new}"));
                }
                if !m.tags.is_empty() {
                    text.push_str(&format!("\nTags        {}", m.tags.join(", ")));
                }
                if !m.details.is_empty() {
                    text.push_str(&format!("\n\n{}", m.details));
                }
                render_reader(frame, body, app, "Memory detail", &text);
            }
        }
        AppMode::Evidence => {
            let split = Layout::vertical([Constraint::Length(7), Constraint::Min(4)]).split(body);
            render_evidence_list(frame, split[0], app);
            render_evidence_detail(frame, split[1], app);
        }
        _ => {
            if body.height >= 14 {
                let split =
                    Layout::vertical([Constraint::Percentage(50), Constraint::Min(6)]).split(body);
                render_results(frame, split[0], app);
                render_detail(frame, split[1], app);
            } else {
                render_results(frame, body, app);
            }
        }
    }
    render_footer(frame, regions[2], app);
}

fn render_reader(frame: &mut Frame<'_>, area: Rect, app: &App, title: &str, text: &str) {
    let safe: String = text
        .chars()
        .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
        .collect();
    let lines = wrap_preview_text(&safe, area.width.saturating_sub(2));
    let max = lines
        .len()
        .saturating_sub(usize::from(area.height.saturating_sub(2)))
        .min(u16::MAX as usize) as u16;
    let offset = app.detail_offset.get().min(max);
    app.detail_offset.set(offset);
    let caption = if max > 0 {
        format!("{title}  line {}/{}", usize::from(offset) + 1, lines.len())
    } else {
        title.to_owned()
    };
    frame.render_widget(
        Paragraph::new(lines)
            .block(theme::panel(caption))
            .scroll((offset, 0)),
        area,
    );
}

fn render_integrations(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let Some(scan) = &app.integration_report else {
        return;
    };
    let Some(report) = &app.integration_status else {
        render_reader(frame, area, app, "Activation unavailable", &app.status);
        return;
    };
    let panes = if area.width >= 82 {
        Layout::horizontal([Constraint::Length(43), Constraint::Min(20)]).split(area)
    } else {
        Layout::vertical([Constraint::Max(8), Constraint::Min(6)]).split(area)
    };
    let page = usize::from(panes[0].height.saturating_sub(2)).max(1);
    let first = viewport_start(app.selected_integration, report.integrations.len(), page);
    let items = report
        .integrations
        .iter()
        .enumerate()
        .skip(first)
        .take(page)
        .map(|(idx, row)| {
            let selected = idx == app.selected_integration;
            let state = crate::activation_state_name(row.state);
            let marker = if selected { ">" } else { " " };
            let style = if selected {
                theme::selected()
            } else if state == "active" {
                theme::live()
            } else {
                theme::dim()
            };
            ListItem::new(Line::styled(
                format!("{marker} {:<13} {state}", row.name),
                style,
            ))
        })
        .collect::<Vec<_>>();
    let title = format!("Integrations  {} detected", scan.detected_count);
    frame.render_widget(List::new(items).block(theme::panel(title)), panes[0]);
    if let Some(row) = report.integrations.get(app.selected_integration) {
        let mut text = format!(
            "{}  /  {}\n\n{}",
            row.name,
            crate::activation_state_name(row.state),
            row.next_step
        );
        if let Some(n) = row.last_recall_result_count {
            text.push_str(&format!(
                "\n\nLast recall returned {n} {}.",
                if n == 1 { "record" } else { "records" }
            ));
        }
        if let Some(age) = row.receipt_age_seconds {
            text.push_str(&format!("\nReceipt age at scan  {age}s"));
        }
        if let Some(class) = &row.last_recall_query_class {
            text.push_str(&format!("\nQuery  {class}"));
        }
        text.push_str(&format!("\n\nProject  {}", scan.root.display()));
        match &app.project_health {
            Ok(Some(info)) => {
                text.push_str(&format!(
                    "\n{} of {} live records match this project\n{} current project captures",
                    info.matched_project, info.live, info.captures
                ));
                if let Some(time) = info
                    .latest_capture_unix
                    .and_then(|v| chrono::DateTime::from_timestamp(v, 0))
                {
                    text.push_str(&format!(
                        "\nLast capture  {}",
                        time.format("%Y-%m-%d %H:%M UTC")
                    ));
                }
                if info.missing_project + info.placeholder_project > 0 {
                    text.push_str(&format!(
                        "\nReview routing  {} unassigned, {} placeholder",
                        info.missing_project, info.placeholder_project
                    ));
                }
            }
            Ok(None) => text.push_str(
                "\nNo matching activation manifest. Review tree-ring doctor in this checkout.",
            ),
            Err(err) => text.push_str(&format!("\nStore check failed  {err}")),
        }
        if !row.managed_paths.is_empty() {
            text.push_str(&format!(
                "\nManaged files\n{}",
                row.managed_paths.join("\n")
            ));
        }
        if let Some(found) = scan.by_id(&row.id) {
            if !found.markers.is_empty() {
                text.push_str(&format!(
                    "\nDetected  {}",
                    tree_ring_memory_cli::activation::adapters::format_markers(&found.markers)
                ));
            }
        }
        render_reader(frame, panes[1], app, "Activation and recall", &text);
    }
}

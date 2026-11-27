import { div } from "gpui-kit";
import { h_flex, v_flex, v_virtual_list, Scrollbar } from "gpui-base";
import { theme, settings } from "herdr";

const TAB_HEIGHT = 30;
const STATUS_HEIGHT = 30;
const HEADER_HEIGHT = 28;
const GUTTER_WIDTH = 48;

function currentIndex(tab) {
  return Math.max(0, Math.min(tab.activeResult ?? 0, tab.results.length - 1));
}

function cellText(value) {
  if (value === null) return "NULL";
  if (value === "") return '""';
  return value.replace(/[\r\n\t]/g, ch => ({ "\r": "\\r", "\n": "\\n", "\t": "\\t" })[ch]);
}

function clipboardRow(row) {
  return row.map(value => {
    if (value === null) return "NULL";
    return !value || value === "NULL" || /[\t\r\n"]/.test(value)
      ? '"' + value.replace(/"/g, '""') + '"'
      : value;
  }).join("\t");
}

function gridCell(text, width, height, t) {
  return div().w(width).h(height).px(10).flex_none().flex().items_center()
    .overflow_hidden().border_r(1).border_color(t.border)
    .child(div().w_full().truncate().child(text));
}

function renderGrid(tab, index, result, height, invalidate, t) {
  const font = settings();
  const size = Math.max(11, Number(font.font_size) || 13);
  const rowHeight = Math.ceil(size * 1.8);
  const widths = result.columns.map(name => Math.min(320, Math.max(144, name.length * size * 0.7 + 24)));
  const width = widths.reduce((sum, n) => sum + n, GUTTER_WIDTH);
  const id = `sql-result-${tab.id}-${index}`;
  const rows = result.rows;
  const selectedRow = tab.selectedRow;
  const stillCurrent = () => tab.results[currentIndex(tab)] === result;
  const row = (values, i) => h_flex().w_full().h(rowHeight).flex_none().items_center()
    .border_b(1).border_color(t.border).cursor_pointer().hover(s => s.bg(t.hover))
    .when(i === selectedRow, e => e.bg(t.selected))
    .child(gridCell(String(i + 1), GUTTER_WIDTH, rowHeight, t).text_color(t.muted))
    .children(widths.map((w, column) => gridCell(cellText(values[column]), w, rowHeight, t)
      .when(values[column] === null || values[column] === "", e => e.text_color(t.muted))));
  const header = h_flex().w_full().h(HEADER_HEIGHT).flex_none().items_center().bg(t.chrome)
    .border_b(1).border_color(t.border).font_semibold()
    .child(gridCell("#", GUTTER_WIDTH, HEADER_HEIGHT, t).text_color(t.muted))
    .children(result.columns.map((name, i) => gridCell(name, widths[i], HEADER_HEIGHT, t)));
  const bodyHeight = Math.max(0, height - HEADER_HEIGHT);
  const inner = v_flex().min_w(width).w_full().h_full().child(header);
  if (rows.length) {
    inner.child(div().w_full().h(bodyHeight).child(
      v_virtual_list(id, rows.length, rowHeight, i => String(i), range => {
        const visible = [];
        for (let i = range.start; i < range.end; i++) visible.push(row(rows[i], i));
        return visible;
      }).size_full().on_item_click((key, cx) => {
        if (!stillCurrent()) return;
        tab.selectedRow = Number(key);
        invalidate(cx);
      })
    ));
  } else {
    inner.child(div().px(12).py(8).text_color(t.muted).text_size(12)
      .child(result.truncated ? "Row data not retained (display limit)" : "No rows returned"));
  }
  return div().relative().w_full().h(height).min_h(0).overflow_hidden()
    .font_family(font.font_family ?? "JetBrains Mono").text_size(size)
    .child(div().id(`${id}-x`).size_full().overflow_x_scrollbar().child(inner))
    .when(rows.length > 0, e => e.child(Scrollbar.vertical(id).viewport_from_layout()
      .absolute().top(HEADER_HEIGHT).bottom(0).left(0).right(0)));
}

function resultStatus(result) {
  const parts = [];
  if (result.command) parts.push(result.command);
  if (result.rowCount != null) {
    const label = result.columns.length ? "returned" : "affected";
    parts.push(`${result.rowCount} ${result.rowCount === 1 ? "row" : "rows"} ${label}`);
  }
  return parts.join("   |   ") || "Completed";

}

function elapsedLabel(ms) {
  return ms < 1000 ? `${Math.round(ms)} ms` : `${(ms / 1000).toFixed(2)} s`;
}

export function renderResults(tab, height, invalidate) {
  const t = theme();
  const index = currentIndex(tab);
  const result = tab.results[index];
  const panel = v_flex().w_full().h(Math.max(0, height)).flex_none().min_h(0)
    .overflow_hidden().bg(t.surface).text_color(t.foreground).text_size(12)
    .child(h_flex().w_full().h(TAB_HEIGHT).flex_none().items_center().bg(t.chrome).border_b(1).border_color(t.border)
      .child(div().px(10).flex_none().font_semibold().child("Results"))
      .child(div().flex_1().min_w(0).h_full().relative()
        .child(div().id(`sql-result-tabs-${tab.id}`).size_full().overflow_x_scrollbar()
          .child(h_flex().h_full().items_center().gap(2).children(tab.results.map((entry, i) =>
            div().id(`sql-result-tab-${tab.id}-${i}`).h(TAB_HEIGHT - 4).px(10).flex_none().flex().items_center()
              .rounded(4).cursor_pointer().hover(s => s.bg(t.hover))
              .when(i === index, e => e.bg(t.selected))
              .text_color(entry.error ? t.ansi1 : i === index ? t.foreground : t.muted)
              .on_click((_e, cx) => {
                if (tab.results[i] !== entry) return;
                tab.activeResult = i;
                tab.selectedRow = null;
                invalidate(cx);
              }).child(`Statement ${entry.statement ?? i + 1}${entry.error ? " • Error" : ""}`))))))
      .when(Boolean(tab.running), e => e.child(div().px(10).flex_none().text_color(t.accent).child("Running…"))));
  if (!result) {
    return panel.child(div().flex_1().min_h(0).p(12).text_color(t.muted)
      .child(tab.running ? "Waiting for statement output…" : "No results yet"));
  }

  const selected = result.rows[tab.selectedRow];
  const status = result.error
    ? `Statement ${result.statement ?? index + 1} failed. ${index ? `${index} earlier ${index === 1 ? "statement" : "statements"} completed.` : "No earlier statements completed."}`
    : resultStatus(result);
  panel.child(h_flex().w_full().h(STATUS_HEIGHT).flex_none().px(10).gap(10).items_center().border_b(1).border_color(t.border)
    .child(div().flex_1().min_w(0).truncate().text_color(result.error ? t.ansi1 : t.muted).tooltip(status).child(status))
    .when(result.elapsedMs != null, e => e.child(div().flex_none().text_color(t.muted).child(elapsedLabel(result.elapsedMs))))
    .when(result.truncated, e => e.child(div().flex_none().text_color(t.accent)
      .tooltip(`Display limit: ${result.rows.length} rows retained`).child("Truncated")))
    .when(result.columns.length > 0, e => e.child(div().id(`sql-copy-row-${tab.id}`).flex_none().px(8).h(24).flex().items_center().rounded(4)
      .text_color(selected ? t.foreground : t.muted).child("Copy row")
      .when(Boolean(selected), button => button.bg(t.raised).cursor_pointer().hover(s => s.bg(t.hover))
        .tooltip(`Copy row ${tab.selectedRow + 1} as tab-separated values`)
        .on_click((_event, cx) => {
          if (tab.results[currentIndex(tab)] !== result || result.rows[tab.selectedRow] !== selected) return;
          cx.write_to_clipboard(clipboardRow(selected));
        })))));

  const bodyHeight = Math.max(0, height - TAB_HEIGHT - STATUS_HEIGHT);
  if (result.error) {
    panel.child(div().w_full().h(bodyHeight).relative().child(div().id(`sql-result-error-${tab.id}`).size_full()
      .overflow_y_scrollbar().p(12).text_color(t.ansi1).child(result.error)));
  } else if (result.columns.length) {
    panel.child(renderGrid(tab, index, result, bodyHeight, invalidate, t));
  } else {
    panel.child(div().flex_1().min_h(0).p(12).text_color(t.muted).child(result.command || "Statement completed"));
  }
  return panel;
}

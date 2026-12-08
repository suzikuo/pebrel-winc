import { esc, icon } from "./dom.js";

export function createCommandPalette({ getCommands = () => [], rootId = "cmdk-root" } = {}) {
  let commands = [];
  let filtered = [];
  let activeIndex = 0;
  let query = "";
  let open = false;

  const root = () => document.getElementById(rootId);

  function matches(item, q) {
    if (!q) return true;
    const hay = `${item.label || ""} ${item.hint || ""} ${item.group || ""} ${item.keywords || ""}`.toLowerCase();
    return q
      .toLowerCase()
      .split(/\s+/)
      .filter(Boolean)
      .every((part) => hay.includes(part));
  }

  function close() {
    if (!open) return;
    open = false;
    const el = root();
    if (el) el.innerHTML = "";
    document.body.classList.remove("cmdk-open");
    document.removeEventListener("keydown", onDocKey, true);
  }

  function syncActive() {
    const el = root();
    if (!el) return;
    el.querySelectorAll("[data-cmdk-index]").forEach((btn) => {
      const on = Number(btn.dataset.cmdkIndex) === activeIndex;
      btn.classList.toggle("active", on);
      btn.setAttribute("aria-selected", on ? "true" : "false");
    });
    el.querySelector(".cmdk-item.active")?.scrollIntoView({ block: "nearest" });
  }

  function runIndex(index) {
    const item = filtered[index];
    close();
    if (item && typeof item.run === "function") item.run();
  }

  function renderList() {
    const el = root();
    if (!el) return;
    const list = el.querySelector(".cmdk-list");
    if (!list) return;
    if (!filtered.length) {
      list.innerHTML = `<div class="cmdk-empty">无匹配命令</div>`;
      return;
    }
    if (activeIndex >= filtered.length) activeIndex = Math.max(0, filtered.length - 1);
    const groups = [];
    const byGroup = new Map();
    for (const item of filtered) {
      const g = item.group || "命令";
      if (!byGroup.has(g)) {
        byGroup.set(g, []);
        groups.push(g);
      }
      byGroup.get(g).push(item);
    }
    let cursor = 0;
    list.innerHTML = groups
      .map(
        (group) => `
        <div class="cmdk-group">
          <div class="cmdk-group-label">${esc(group)}</div>
          ${byGroup
            .get(group)
            .map((item) => {
              const idx = cursor++;
              return `<button type="button" class="cmdk-item${idx === activeIndex ? " active" : ""}" data-cmdk-index="${idx}" role="option" aria-selected="${
                idx === activeIndex
              }">
                <span class="cmdk-item-label">${esc(item.label)}</span>
                ${item.hint ? `<span class="cmdk-item-hint">${esc(item.hint)}</span>` : ""}
                ${item.badge ? `<span class="cmdk-item-badge">${esc(item.badge)}</span>` : ""}
              </button>`;
            })
            .join("")}
        </div>`
      )
      .join("");
    list.querySelectorAll("[data-cmdk-index]").forEach((btn) => {
      const idx = Number(btn.dataset.cmdkIndex);
      btn.addEventListener("mousemove", () => {
        if (idx !== activeIndex) {
          activeIndex = idx;
          syncActive();
        }
      });
      btn.addEventListener("click", () => runIndex(idx));
    });
    syncActive();
  }

  function onInputKey(e) {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      activeIndex = filtered.length ? (activeIndex + 1) % filtered.length : 0;
      syncActive();
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      activeIndex = filtered.length ? (activeIndex - 1 + filtered.length) % filtered.length : 0;
      syncActive();
    } else if (e.key === "Enter") {
      e.preventDefault();
      runIndex(activeIndex);
    }
  }

  function onDocKey(e) {
    if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      close();
    }
  }

  function openPalette() {
    if (open) return;
    const el = root();
    if (!el) return;
    commands = getCommands() || [];
    query = "";
    filtered = commands.slice();
    activeIndex = 0;
    open = true;
    document.body.classList.add("cmdk-open");
    el.innerHTML = `
      <div class="cmdk-backdrop" data-cmdk-backdrop>
        <div class="cmdk-panel glass" role="dialog" aria-modal="true" aria-label="命令面板">
          <div class="cmdk-search">
            ${icon("search")}
            <input class="cmdk-input" type="text" data-cmdk-input placeholder="搜索项目 / 工作台 / 成员终端 / 操作…" autocomplete="off" spellcheck="false">
            <span class="cmdk-esc">Esc</span>
          </div>
          <div class="cmdk-list" role="listbox" aria-label="命令列表"></div>
        </div>
      </div>`;
    const input = el.querySelector("[data-cmdk-input]");
    input?.addEventListener("input", () => {
      query = input.value;
      filtered = commands.filter((item) => matches(item, query));
      activeIndex = 0;
      renderList();
    });
    input?.addEventListener("keydown", onInputKey);
    el.querySelector("[data-cmdk-backdrop]")?.addEventListener("mousedown", (e) => {
      if (e.target.hasAttribute?.("data-cmdk-backdrop")) close();
    });
    document.addEventListener("keydown", onDocKey, true);
    renderList();
    input?.focus();
  }

  return {
    open: openPalette,
    close,
    toggle() {
      if (open) close();
      else openPalette();
    },
    isOpen: () => open,
  };
}

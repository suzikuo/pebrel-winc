import { esc, icon } from "./dom.js";

let active = null;

function ensureRoot() {
  let root = document.getElementById("dialog-root");
  if (!root) {
    root = document.createElement("div");
    root.id = "dialog-root";
    document.body.appendChild(root);
  }
  return root;
}

export function confirmDialog({ title, desc = "", confirmLabel = "确认", cancelLabel = "取消", danger = false } = {}) {
  return openDialog({ title, desc, confirmLabel, cancelLabel, danger }).then((value) => value === true);
}

export function promptDialog({
  title,
  desc = "",
  label = "值",
  placeholder = "",
  value = "",
  confirmLabel = "确认",
  danger = false,
  validate = null,
} = {}) {
  return openDialog({
    title,
    desc,
    confirmLabel,
    danger,
    prompt: { label, placeholder, value, validate },
  }).then((result) => (typeof result === "string" ? result : null));
}

export function choiceDialog({ title, desc = "", choices = [], cancelValue = null } = {}) {
  if (active) active.cancel();
  return new Promise((resolve) => {
    const root = ensureRoot();
    const id = `dialog-title-${Date.now()}`;
    const list = Array.isArray(choices) ? choices : [];
    const btnClass = (kind) => (kind === "primary" ? "btn-primary" : kind === "danger" ? "btn-danger" : "btn-ghost");
    root.innerHTML = `
      <div class="dialog-backdrop" data-dialog-backdrop>
        <div class="dialog glass" role="dialog" aria-modal="true" aria-labelledby="${id}">
          <header class="dialog-head">
            <h2 id="${id}">${esc(title || "请选择")}</h2>
          </header>
          <div class="dialog-body">${desc ? `<p class="muted dialog-desc">${esc(desc)}</p>` : ""}</div>
          <footer class="dialog-actions choices">
            ${list
              .map(
                (choice, index) =>
                  `<button type="button" class="btn ${btnClass(choice.kind)}" data-choice-index="${index}">${esc(
                    choice.label || "确定"
                  )}</button>`
              )
              .join("")}
          </footer>
        </div>
      </div>`;
    const backdrop = root.querySelector("[data-dialog-backdrop]");
    const buttons = [...root.querySelectorAll("[data-choice-index]")];

    let settled = false;
    const finish = (value) => {
      if (settled) return;
      settled = true;
      document.removeEventListener("keydown", onKey, true);
      backdrop.remove();
      active = null;
      resolve(value);
    };
    const cancel = () => finish(cancelValue);
    active = { cancel };

    buttons.forEach((btn, index) => {
      btn.addEventListener("click", () => finish(list[index]?.value ?? null));
    });

    const onKey = (e) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        cancel();
        return;
      }
      if (e.key === "Tab") {
        if (!buttons.length) return;
        e.preventDefault();
        const idx = buttons.indexOf(document.activeElement);
        const next = buttons[(idx + (e.shiftKey ? -1 : 1) + buttons.length) % buttons.length];
        next?.focus();
      }
    };

    backdrop?.addEventListener("click", (e) => {
      if (e.target === backdrop) cancel();
    });
    document.addEventListener("keydown", onKey, true);

    const initial = buttons[list.findIndex((c) => c?.autofocus)] || buttons[0];
    setTimeout(() => initial?.focus(), 30);
  });
}

function openDialog(opts) {
  if (active) active.cancel();
  return new Promise((resolve) => {
    const root = ensureRoot();
    const id = `dialog-title-${Date.now()}`;
    const prompt = opts.prompt || null;
    root.innerHTML = `
      <div class="dialog-backdrop" data-dialog-backdrop>
        <div class="dialog glass" role="dialog" aria-modal="true" aria-labelledby="${id}">
          <header class="dialog-head">
            <h2 id="${id}">${esc(opts.title || "确认")}</h2>
          </header>
          <div class="dialog-body">
            ${opts.desc ? `<p class="muted dialog-desc">${esc(opts.desc)}</p>` : ""}
            ${
              prompt
                ? `<label class="field"><span>${esc(prompt.label)}</span>
                     <input class="input" name="value" value="${esc(prompt.value || "")}" placeholder="${esc(
                       prompt.placeholder || ""
                     )}" autocomplete="off" inputmode="text" spellcheck="false"></label>
                   <div class="form-error" data-dialog-error hidden></div>`
                : ""
            }
          </div>
          <footer class="dialog-actions">
            <button type="button" class="btn btn-ghost" data-dialog-cancel>${esc(opts.cancelLabel || "取消")}</button>
            <button type="button" class="btn ${opts.danger ? "btn-danger" : "btn-primary"}" data-dialog-confirm>${esc(
              opts.confirmLabel || "确认"
            )}</button>
          </footer>
        </div>
      </div>`;
    const backdrop = root.querySelector("[data-dialog-backdrop]");
    const input = root.querySelector('input[name="value"]');
    const errorEl = root.querySelector("[data-dialog-error]");
    const confirmBtn = root.querySelector("[data-dialog-confirm]");
    const cancelBtn = root.querySelector("[data-dialog-cancel]");

    let settled = false;
    const finish = (result) => {
      if (settled) return;
      settled = true;
      document.removeEventListener("keydown", onKey, true);
      backdrop.remove();
      active = null;
      resolve(result);
    };
    const cancel = () => finish(prompt ? null : false);
    active = { cancel };

    const submit = () => {
      if (!prompt) return finish(true);
      const value = String(input?.value || "").trim();
      const message = typeof prompt.validate === "function" ? prompt.validate(value) : "";
      if (message) {
        if (errorEl) {
          errorEl.textContent = message;
          errorEl.hidden = false;
        }
        input?.focus();
        return undefined;
      }
      return finish(value);
    };

    const onKey = (e) => {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        cancel();
        return;
      }
      if (e.key === "Enter" && (e.target === confirmBtn || (prompt && e.target === input))) {
        e.preventDefault();
        e.stopPropagation();
        submit();
        return;
      }
      if (e.key === "Tab") {
        const focusables = [cancelBtn, confirmBtn].filter(Boolean);
        if (!focusables.length) return;
        e.preventDefault();
        const idx = focusables.indexOf(document.activeElement);
        const next = focusables[(idx + (e.shiftKey ? -1 : 1) + focusables.length) % focusables.length];
        next?.focus();
      }
    };

    confirmBtn?.addEventListener("click", submit);
    cancelBtn?.addEventListener("click", cancel);
    backdrop?.addEventListener("click", (e) => {
      if (e.target === backdrop) cancel();
    });
    input?.addEventListener("input", () => {
      if (errorEl && !errorEl.hidden) {
        errorEl.hidden = true;
        errorEl.textContent = "";
      }
    });
    document.addEventListener("keydown", onKey, true);

    setTimeout(() => {
      if (prompt) input?.focus();
      else if (opts.danger) cancelBtn?.focus();
      else confirmBtn?.focus();
    }, 30);
    if (prompt && input) input.select();
  });
}

// Versioned interactive chat cards: definition normalization, response
// validation, state visibility and result summaries. Kept independent from the
// HTTP/UI layers so the Hub and MCP tools share one authority for card rules.

export const CARD_VERSION = 1;
export const MAX_CARD_QUESTIONS = 8;
export const MAX_CARD_OPTIONS = 20;
const DEFAULT_TEXT_MAX = 280;

export class CardError extends Error {
  constructor(code, status = 400, extra = {}) {
    super(code);
    this.code = code;
    this.status = status;
    if (extra.field) this.field = extra.field;
    if (extra.detail) this.detail = extra.detail;
    if (extra.card_state) this.card_state = extra.card_state;
  }
}

const isObject = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
const textLength = (value) => Array.from(String(value ?? "")).length;

function boundedText(value, field, { required = false, max = 4000 } = {}) {
  if (value == null) {
    if (required) throw new CardError("invalid_card", 400, { field });
    return "";
  }
  if (typeof value !== "string") throw new CardError("invalid_card", 400, { field });
  const trimmed = value.trim();
  if (required && !trimmed) throw new CardError("invalid_card", 400, { field });
  if (textLength(trimmed) > max) throw new CardError("invalid_card", 400, { field });
  return trimmed;
}

function normalizeIdentifier(raw, fallback, field) {
  if (raw == null || raw === "") return fallback;
  if (typeof raw !== "string") throw new CardError("invalid_card", 400, { field });
  const id = raw.trim();
  if (!/^[A-Za-z0-9_.-]{1,40}$/.test(id)) throw new CardError("invalid_card", 400, { field });
  return id;
}

function normalizeOptions(rawOptions, questionId) {
  if (!Array.isArray(rawOptions) || rawOptions.length < 2 || rawOptions.length > MAX_CARD_OPTIONS) {
    throw new CardError("invalid_card", 400, { field: `${questionId}.options` });
  }
  const seen = new Set();
  return rawOptions.map((option, index) => {
    if (!isObject(option)) throw new CardError("invalid_card", 400, { field: `${questionId}.options` });
    const id = normalizeIdentifier(option.id, `o${index + 1}`, `${questionId}.options`);
    if (seen.has(id)) throw new CardError("invalid_card", 400, { field: `${questionId}.options` });
    seen.add(id);
    const label = boundedText(option.label ?? option.text ?? option.title, `${questionId}.${id}.label`, { required: true, max: 240 });
    const description = boundedText(option.description ?? option.detail, `${questionId}.${id}.description`, { max: 800 });
    return { id, label, ...(description ? { description } : {}) };
  });
}

function normalizeQuestion(raw, index, seen) {
  if (!isObject(raw)) throw new CardError("invalid_card", 400, { field: `questions[${index}]` });
  const id = normalizeIdentifier(raw.id, `q${index + 1}`, `questions[${index}].id`);
  if (seen.has(id)) throw new CardError("invalid_card", 400, { field: `questions[${index}].id` });
  seen.add(id);
  const rawType = String(raw.type ?? "single").trim().toLowerCase();
  const type = ({ single: "single", single_choice: "single", radio: "single", multi: "multi", multi_choice: "multi", multi_select: "multi", checkbox: "multi", text: "text", feedback: "text", input: "text" })[rawType];
  if (!type) throw new CardError("invalid_card", 400, { field: `questions[${index}].type` });
  const prompt = boundedText(raw.prompt ?? raw.label ?? raw.title, `${id}.prompt`, { required: true, max: 1000 });
  const required = raw.required === undefined ? type !== "text" : Boolean(raw.required);
  if (type === "single") {
    const options = normalizeOptions(raw.options, id);
    return { id, type, prompt, required, options };
  }
  if (type === "multi") {
    const options = normalizeOptions(raw.options, id);
    const fallbackMin = required ? 1 : 0;
    const minRaw = raw.min ?? raw.min_selected ?? fallbackMin;
    const maxRaw = raw.max ?? raw.max_selected ?? options.length;
    const min = Number(minRaw);
    const max = Number(maxRaw);
    if (!Number.isInteger(min) || !Number.isInteger(max) || min < 0 || max < 1 || min > max || max > options.length) {
      throw new CardError("invalid_card", 400, { field: `${id}.min` });
    }
    if (required && min < 1) throw new CardError("invalid_card", 400, { field: `${id}.min` });
    return { id, type, prompt, required, options, min, max };
  }
  const maxLength = Number(raw.max_length ?? raw.max_chars ?? DEFAULT_TEXT_MAX);
  if (!Number.isInteger(maxLength) || maxLength < 1 || maxLength > 2000) {
    throw new CardError("invalid_card", 400, { field: `${id}.max_length` });
  }
  const placeholder = boundedText(raw.placeholder, `${id}.placeholder`, { max: 200 });
  return { id, type, prompt, required, max_length: maxLength, ...(placeholder ? { placeholder } : {}) };
}

/**
 * Normalize and validate a card definition supplied by an agent. Responder
 * identities are limited to the known roster plus the local human principal.
 */
export function normalizeCardDefinition(input, { roster = [], nowMs = Date.now() } = {}) {
  if (!isObject(input)) throw new CardError("invalid_card", 400, { field: "card" });
  const version = input.version === undefined ? CARD_VERSION : Number(input.version);
  if (version !== CARD_VERSION) throw new CardError("unsupported_card_version", 400, { field: "version" });
  const title = boundedText(input.title, "title", { required: true, max: 200 });
  const description = boundedText(input.description ?? input.body, "description", { max: 2000 });
  const visibilityRaw = String(input.visibility ?? input.audience ?? "author").trim().toLowerCase();
  if (!["author", "shared"].includes(visibilityRaw)) throw new CardError("invalid_card", 400, { field: "visibility" });
  const known = new Set(["human", ...roster.map((id) => String(id))]);
  let responderList = input.responders ?? input.to ?? ["human"];
  if (typeof responderList === "string") responderList = [responderList];
  if (!Array.isArray(responderList) || responderList.length === 0) {
    throw new CardError("invalid_card_responders", 400, { field: "responders" });
  }
  const responders = [];
  for (const raw of responderList) {
    if (raw === "all") {
      for (const id of known) if (!responders.includes(id)) responders.push(id);
      continue;
    }
    if (typeof raw !== "string") throw new CardError("invalid_card_responders", 400, { field: "responders" });
    const id = raw.trim();
    if (!id || !known.has(id)) throw new CardError("invalid_card_responders", 400, { field: "responders" });
    if (!responders.includes(id)) responders.push(id);
  }
  if (!responders.length) throw new CardError("invalid_card_responders", 400, { field: "responders" });
  if (!Array.isArray(input.questions) || input.questions.length < 1 || input.questions.length > MAX_CARD_QUESTIONS) {
    throw new CardError("invalid_card", 400, { field: "questions" });
  }
  const seen = new Set();
  const questions = input.questions.map((question, index) => normalizeQuestion(question, index, seen));
  const quick = Boolean(input.quick_submit ?? input.quick ?? false);
  if (quick && (questions.length !== 1 || questions[0].type !== "single" || questions[0].required === false)) {
    throw new CardError("invalid_quick_card", 400, { field: "quick_submit" });
  }
  let expiresAt = null;
  if (input.expires_at != null && input.expires_at !== "") {
    const parsed = Date.parse(String(input.expires_at));
    if (!Number.isFinite(parsed)) throw new CardError("invalid_card", 400, { field: "expires_at" });
    expiresAt = new Date(parsed).toISOString();
  } else if (input.expires_in_sec != null) {
    const seconds = Number(input.expires_in_sec);
    if (!Number.isFinite(seconds) || seconds < 1 || seconds > 30 * 24 * 3600) {
      throw new CardError("invalid_card", 400, { field: "expires_in_sec" });
    }
    expiresAt = new Date(nowMs + Math.trunc(seconds) * 1000).toISOString();
  }
  const submitLabel = boundedText(input.submit_label, "submit_label", { max: 40 });
  return {
    version: CARD_VERSION,
    title,
    ...(description ? { description } : {}),
    questions,
    quick_submit: quick,
    ...(submitLabel ? { submit_label: submitLabel } : {}),
    visibility: visibilityRaw,
    responders,
    ...(expiresAt ? { expires_at: expiresAt } : {}),
  };
}

/** Human-readable fallback body so normal messages and older clients can read the card. */
export function formatCardSummary(def) {
  const lines = [def.title];
  if (def.description) lines.push(def.description);
  lines.push("");
  def.questions.forEach((question, index) => {
    const required = question.required ? "（必填）" : "（可选）";
    lines.push(`${index + 1}. ${question.prompt}${required}`);
    for (const option of question.options ?? []) {
      lines.push(`   - ${option.label}${option.description ? `：${option.description}` : ""}`);
    }
    if (question.type === "text") lines.push(`   （简短反馈，最多 ${question.max_length} 字）`);
  });
  lines.push("", def.quick_submit ? "请直接点击卡片选项作答。" : "请在卡片中作答并提交。");
  return lines.join("\n");
}

function extractAnswers(raw) {
  if (Array.isArray(raw)) return raw;
  if (isObject(raw)) {
    if (Array.isArray(raw.answers)) return raw.answers;
    if (isObject(raw.response)) return extractAnswers(raw.response);
  }
  if (raw == null) return [];
  throw new CardError("invalid_card_response", 400);
}

/**
 * Validate one submission against the card definition. First release records
 * one answer per card, so every required question must be answered together.
 */
export function validateCardResponse(def, raw) {
  const answers = extractAnswers(raw);
  const byQuestion = new Map();
  for (const entry of answers) {
    if (!isObject(entry) || typeof entry.question_id !== "string") {
      throw new CardError("invalid_card_response", 400);
    }
    const qid = entry.question_id.trim();
    if (!qid) throw new CardError("invalid_card_response", 400);
    if (byQuestion.has(qid)) throw new CardError("invalid_card_response", 400, { field: qid });
    byQuestion.set(qid, entry);
  }
  const known = new Map(def.questions.map((question) => [question.id, question]));
  for (const qid of byQuestion.keys()) {
    if (!known.has(qid)) throw new CardError("unknown_question", 400, { field: qid });
  }
  const normalized = [];
  for (const question of def.questions) {
    const entry = byQuestion.get(question.id);
    if (question.type === "text") {
      const rawText = entry?.text ?? "";
      if (typeof rawText !== "string") throw new CardError("invalid_card_response", 400, { field: question.id });
      if (textLength(rawText) > question.max_length) {
        throw new CardError("text_too_long", 400, { field: question.id, detail: String(question.max_length) });
      }
      if (question.required && !rawText.trim()) throw new CardError("missing_answer", 400, { field: question.id });
      normalized.push({ question_id: question.id, text: rawText });
      continue;
    }
    const rawIds = entry?.option_ids ?? entry?.options ?? (typeof entry?.option_id === "string" ? [entry.option_id] : []);
    if (!Array.isArray(rawIds) || rawIds.some((id) => typeof id !== "string")) {
      throw new CardError("invalid_card_response", 400, { field: question.id });
    }
    const optionIds = [];
    for (const id of rawIds) {
      if (!optionIds.includes(id)) optionIds.push(id);
    }
    const validIds = new Set(question.options.map((option) => option.id));
    for (const id of optionIds) {
      if (!validIds.has(id)) throw new CardError("invalid_option", 400, { field: question.id, detail: id });
    }
    if (question.type === "single") {
      if (optionIds.length === 0 && question.required) throw new CardError("missing_answer", 400, { field: question.id });
      if (optionIds.length > 1) throw new CardError("selection_limit", 400, { field: question.id, detail: "1" });
    } else {
      if (question.required && optionIds.length < Math.max(1, question.min)) {
        throw new CardError("missing_answer", 400, { field: question.id, detail: String(Math.max(1, question.min)) });
      }
      if (optionIds.length < question.min || optionIds.length > question.max) {
        throw new CardError("selection_limit", 400, { field: question.id, detail: `${question.min}-${question.max}` });
      }
    }
    normalized.push({ question_id: question.id, option_ids: optionIds });
  }
  return { answers: normalized };
}

function answerDisplay(question, answer) {
  if (question.type === "text") return String(answer.text ?? "").trim();
  const labels = new Map((question.options ?? []).map((option) => [option.id, option.label]));
  return (answer.option_ids ?? []).map((id) => labels.get(id) ?? id).join("、");
}

export function formatCardResultBody(def, response) {
  const lines = [`【卡片答复】${def.title}`];
  for (const question of def.questions) {
    const answer = response.answers.find((entry) => entry.question_id === question.id);
    const display = answerDisplay(question, answer ?? {});
    lines.push(`${question.prompt}：${display || "（未填写）"}`);
  }
  return lines.join("\n");
}

export function buildCardResult(def, { cardId, threadId, responder, submittedAt, response }) {
  return {
    version: CARD_VERSION,
    card_id: cardId,
    thread_id: threadId,
    title: def.title,
    responder,
    submitted_at: submittedAt,
    answers: def.questions.map((question) => {
      const answer = response.answers.find((entry) => entry.question_id === question.id) ?? {};
      if (question.type === "text") {
        return { question_id: question.id, prompt: question.prompt, type: question.type, text: String(answer.text ?? "") };
      }
      const labels = new Map((question.options ?? []).map((option) => [option.id, option.label]));
      const optionIds = answer.option_ids ?? [];
      return {
        question_id: question.id,
        prompt: question.prompt,
        type: question.type,
        option_ids: optionIds,
        labels: optionIds.map((id) => labels.get(id) ?? id),
      };
    }),
  };
}

/** Stable id makes result-message persistence idempotent across retries/restarts. */
export function resultMessageId(cardMessageId, hash) {
  return `msg_card_result_${hash(String(cardMessageId)).slice(0, 24)}`;
}

export const CARD_RESULT_REDACTED_BODY = "【卡片答复】已提交（内容仅发起人及答复者可见）";

/**
 * One authority for whether a card response (state or result reply) may be
 * read by a viewer. `shared` is group-readable; `author` is limited to the
 * card initiator and the responder who actually answered. A missing viewer
 * (e.g. the global event stream) only sees `shared` content.
 */
export function canSeeCardResponse(def, cardRow, state, viewer) {
  if (def?.visibility === "shared") return true;
  if (viewer == null || viewer === "") return false;
  return viewer === cardRow?.from_id || (state?.answered_by != null && viewer === state.answered_by);
}

/**
 * Public state of one card for a given viewer. Choice values follow the card's
 * visibility rule; status and timestamps remain visible so every client can
 * show submitted/closed/expired states consistently.
 */
export function decorateCardState(def, messageRow, state, viewer, nowMs = Date.now()) {
  const answered = Boolean(state?.answered_at);
  const closed = Boolean(state?.closed_at);
  let status = "open";
  let reason = null;
  if (answered) {
    status = "answered";
    reason = "answered";
  } else if (closed) {
    status = "closed";
    reason = state.close_reason || "closed";
  } else if (def.expires_at && Date.parse(def.expires_at) <= nowMs) {
    status = "expired";
    reason = "expired";
  }
  let response = null;
  if (answered && canSeeCardResponse(def, messageRow, state, viewer) && state.response_json) {
    try {
      response = JSON.parse(state.response_json);
    } catch {
      response = null;
    }
  }
  return {
    status,
    reason,
    expires_at: def.expires_at ?? null,
    answered_at: state?.answered_at ?? null,
    answered_by: state?.answered_by ?? null,
    closed_at: state?.closed_at ?? null,
    closed_by: state?.closed_by ?? null,
    ...(response ? { response } : {}),
  };
}

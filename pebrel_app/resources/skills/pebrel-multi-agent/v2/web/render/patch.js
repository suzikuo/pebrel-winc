function nodeKey(node) {
  if (node.nodeType !== Node.ELEMENT_NODE) return null;
  const d = node.dataset;
  // Interactive controls with the same action may target different records.
  const actionKey = d.action && JSON.stringify([d.action, d.id, d.member, d.thread, d.approval, d.project, d.status, d.tab, d.mode, d.view]);
  const key = node.id || d.key || actionKey || d.member || d.workspaceId || d.run || d.id ||
    (node.localName === "option" ? node.getAttribute("value") : null);
  return key == null ? null : `${node.nodeName}:${key}`;
}

function patchNode(node, next, preserve) {
  if (node.isEqualNode(next)) return;
  if (node.nodeType !== Node.ELEMENT_NODE) {
    node.nodeValue = next.nodeValue;
    return;
  }
  if (preserve && node.matches(preserve)) return;
  for (const attr of [...node.attributes]) {
    if (node.localName === "details" && attr.name === "open") continue;
    if (!next.hasAttribute(attr.name)) node.removeAttribute(attr.name);
  }
  for (const attr of next.attributes) {
    if (node.localName === "details" && attr.name === "open") continue;
    if (attr.name === "aria-expanded" && node.getAttribute("aria-haspopup") === "menu") continue;
    if (node.getAttribute(attr.name) !== attr.value) node.setAttribute(attr.name, attr.value);
  }
  patchChildren(node, next, preserve);
}

function patchChildren(parent, next, preserve) {
  const incoming = [...next.childNodes];
  const keys = new Set(incoming.map(nodeKey).filter(Boolean));
  const byKey = new Map();
  for (const child of [...parent.childNodes]) {
    const key = nodeKey(child);
    if (!key) continue;
    if (keys.has(key)) byKey.set(key, child);
    else child.remove();
  }
  let cursor = parent.firstChild;
  for (const child of incoming) {
    const key = nodeKey(child);
    const current = key ? byKey.get(key) : cursor && !nodeKey(cursor) && cursor.nodeName === child.nodeName ? cursor : null;
    if (current) {
      if (current !== cursor) {
        if (parent.moveBefore && current.isConnected) parent.moveBefore(current, cursor);
        else parent.insertBefore(current, cursor);
      }
      if (key) byKey.delete(key);
      patchNode(current, child, preserve);
      cursor = current.nextSibling;
    } else {
      parent.insertBefore(child, cursor);
    }
  }
  while (cursor) {
    const child = cursor;
    cursor = cursor.nextSibling;
    child.remove();
  }
}

export function patchMarkup(parent, html, { preserve } = {}) {
  if (!parent) return;
  const template = parent.ownerDocument.createElement("template");
  template.innerHTML = html;
  const focused = parent.ownerDocument.activeElement;
  patchChildren(parent, template.content, preserve);
  if (focused?.isConnected && parent.contains(focused) && parent.ownerDocument.activeElement !== focused) {
    focused.focus({ preventScroll: true });
  }
}

export function patchElement(element, html) {
  if (!element) return;
  const template = element.ownerDocument.createElement("template");
  template.innerHTML = html;
  patchNode(element, template.content.firstElementChild);
}

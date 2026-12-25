"use strict";

const $ = (selector) => document.querySelector(selector);
// Local-only select value. Agent IDs cannot contain a colon.
const unassignedFilterValue = ":unassigned";
const mobileBoard = matchMedia("(max-width: 700px)");
const states = [
  "backlog",
  "ready",
  "in_progress",
  "blocked",
  "in_review",
  "done",
  "canceled",
];
const stateNames = {
  backlog: "Backlog",
  ready: "Ready",
  in_progress: "In progress",
  blocked: "Blocked",
  in_review: "In review",
  done: "Done",
  canceled: "Canceled",
};
const kindSymbols = {
  epic: "M14 2 4 14H11L10 22 20 10H13Z",
  story: "M4 4H20V20H4ZM8 9H16M8 14H14",
  task: "M4 12 10 18 20 6",
  bug: "M7 7H17V15A5 5 0 0 1 7 15ZM8 3 10 7M16 3 14 7M3 10H7M17 10H21M3 17 7 15M17 15 21 17M12 12V20",
  subtask: "M5 4V15H20M15 10 20 15 15 20",
  spike: "M12 2 22 12 12 22 2 12Z",
};
const viewSymbols = {
  board: "M5 3.5H19Q21 3.5 21 5.5V18.5Q21 20.5 19 20.5H5Q3 20.5 3 18.5V5.5Q3 3.5 5 3.5ZM7.5 8V14M12 8V16.5M16.5 8V11",
  agents: "M16 7A4 4 0 1 1 8 7A4 4 0 1 1 16 7M4 21V19Q4 14 12 14T20 19V21",
  activity: "M2 12H7L10 4 14 20 17 12H22",
  search: "M17 10A7 7 0 1 1 3 10A7 7 0 1 1 17 10M15 15 21 21",
};
function symbol(drawing) {
  const ns = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(ns, "svg");
  svg.setAttribute("viewBox", "0 0 24 24");
  svg.setAttribute("width", "1em");
  svg.setAttribute("height", "1em");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("focusable", "false");
  const path = document.createElementNS(ns, "path");
  path.setAttribute("d", drawing);
  path.setAttribute("fill", "none");
  path.setAttribute("stroke", "currentColor");
  path.setAttribute("stroke-linecap", "round");
  path.setAttribute("stroke-linejoin", "round");
  path.setAttribute("stroke-width", "1.9");
  svg.append(path);
  return svg;
}
function boardLocationParams() {
  return location.search ? new URLSearchParams(location.search) : boardBookmark.fromHash(location.hash);
}
function syncLocalAccountLink(route) {
  $("#local-account-option a").href = `/human${boardBookmark.fragment(route)}`;
}
const params = boardLocationParams();
const attentionReasons = [
  ["review", "Awaiting review"],
  ["review-mine", "I can review"],
  ["review-other", "Others review"],
  ["changes", "Changes requested"],
  ["closure", "Closure pending"],
  ["expired", "Expired claims"],
  ["blocked", "Blockers"],
  ["evidence", "Evidence needed"],
  ["inactive", "Inactive owner"],
];
const attentionOwners = [
  ["mine", "My assignments"],
  ["other", "Other owners"],
  ["assigned", "Assigned"],
  ["unassigned", "Unassigned"],
];
const attentionSorts = ["priority", "oldest", "newest"];
function attentionFiltersFrom(query = new URLSearchParams()) {
  const reason = query.get("reason");
  const owner = query.get("owner");
  const sort = query.get("sort");
  return {
    reason: attentionReasons.some(([value]) => value === reason) ? reason : "",
    owner: attentionOwners.some(([value]) => value === owner) ? owner : "",
    sort: attentionSorts.includes(sort) ? sort : "priority",
  };
}
let managerSession = "";
const managerLogin = Boolean(document.querySelector('meta[name="workboard-manager-login"]'));
let token = sessionStorage.getItem("workboard-key") || "";
let adminSession = null;
let humanBoardSession = null;
let authVersion = 0;
let selectedProject = params.get("project") || "";
let projectDisplayVersion = 0;
let selectedSprint = params.get("sprint") || "";
function workspaceView(query) {
  const requested = query.get("view");
  return ["board", "attention", "agents", "activity", "planning"].includes(requested) ? requested : "board";
}
let view = workspaceView(params);
let attentionFilters = view === "attention" ? attentionFiltersFrom(params) : attentionFiltersFrom();
let snapshot = null;
let signature = "";
let refreshing = false;
let lastRefresh = 0;
let streamLive = false;
let streamToken = "";
let streamProject = "";
let streamAbort = null;
let wakeTimer = 0;
let detailKey = null;
let detailSubmission = null;
let detailHistoryEntry = null;
let focusSubmission = false;
let detailOpener = null;
let detailClosedByHistory = false;
let createIssueOpener = null;
let detail = null;
let detailVersion = 0;
let detailSignature = "";
let detailRead = 0;
let detailReload = null;
let activityExtra = [];
let activityCursor = null;
let activityLoaded = false;
let activityPageRequest = null;
const sprintDrafts = new Map();
let serverOffset = 0;
let metricsExpired = -1;
const agentWorkloads = new WeakMap();
let agentRosterPending = null;
let agentRosterReadback = null;
const membershipReadbacks = new Map();
let writerAgent = null;
let writerAuthVersion = -1;
let issueActionNotice = "";
let pendingCreatedCard = null;
// Reconcile uncertain writes across form rerenders in this tab, not across tabs.
const operations = new Map();
const retryWindow = 23 * 60 * 60 * 1000; // The server retains keys for 24 hours.
let detailDraft = 0;
const detailPageRequests = new Map();
const issueTransitions = {
  backlog: ["ready", "canceled"],
  ready: ["backlog", "in_progress", "blocked", "canceled"],
  in_progress: ["ready", "blocked", "in_review", "canceled"],
  blocked: ["ready", "in_progress", "backlog", "canceled"],
  in_review: ["in_progress", "blocked", "done", "canceled"],
  done: ["backlog"],
  canceled: ["backlog"],
};
let pendingDetail = linkedIssue(params);

function linkedIssue(route) {
  const key = route.get("issue");
  return key ? {
    key,
    submission: route.get("submission"),
    project: route.get("project") || "",
    attention: workspaceView(route) === "attention",
  } : null;
}

function h(tag, props = {}, ...children) {
  const node = document.createElement(tag);
  for (const [key, value] of Object.entries(props)) {
    if (key.startsWith("on"))
      node.addEventListener(key.slice(2).toLowerCase(), value);
    else if (key === "className") node.className = value;
    else if (key === "text") node.textContent = value;
    else if (typeof value === "boolean") node.toggleAttribute(key, value);
    else if (value !== null && value !== undefined)
      node.setAttribute(key, value);
  }
  for (const child of children.flat(Infinity)) {
    if (child !== null && child !== undefined)
      node.append(
        child instanceof Node ? child : document.createTextNode(String(child)),
      );
  }
  return node;
}
function empty(title, message, icon = viewSymbols.board, action = null) {
  return h(
    "div",
    { className: "empty-state" },
    h("div", { className: "empty-icon", "aria-hidden": "true" }, symbol(icon)),
    h("h2", {}, title),
    h("p", {}, message),
    action,
  );
}
function initials(name) {
  return name
    .split(/[\s_-]+/)
    .filter(Boolean)
    .slice(0, 2)
    .map((p) => p[0])
    .join("")
    .toUpperCase();
}
function avatar(id) {
  return h(
    "span",
    { className: "avatar", "aria-hidden": "true" },
    initials(id),
  );
}
function agentName(id) {
  return snapshot?.agents.find((a) => a.id === id)?.name || id || "Unassigned";
}
function kindBadge(kind) {
  return h(
    "span",
    { className: "issue-kind" },
    h(
      "span",
      { className: `kind-symbol ${kind}`, "aria-hidden": "true" },
      symbol(Object.hasOwn(kindSymbols, kind) ? kindSymbols[kind] : kindSymbols.spike),
    ),
    kind,
  );
}
function stateBadge(state) {
  return h(
    "span",
    { className: "state-badge" },
    h("span", { className: `status-dot ${state}` }),
    stateNames[state] || state,
  );
}
function priority(p) {
  return h(
    "span",
    { className: `priority ${p}` },
    h(
      "span",
      { "aria-hidden": "true" },
      p === "critical" ? "⇈" : p === "high" ? "↑" : p === "low" ? "↓" : "−",
    ),
    p,
  );
}
function absoluteTime(ts) {
  return new Date(ts * 1000).toLocaleString();
}
function age(ts) {
  const elapsed = Math.max(
    0,
    Math.floor((Date.now() + serverOffset) / 1000) - ts,
  );
  if (elapsed < 60) return "just now";
  if (elapsed < 3600) return `${Math.floor(elapsed / 60)}m ago`;
  if (elapsed < 86400) return `${Math.floor(elapsed / 3600)}h ago`;
  return `${Math.floor(elapsed / 86400)}d ago`;
}
function timeNode(ts) {
  return h(
    "time",
    { datetime: new Date(ts * 1000).toISOString(), title: absoluteTime(ts) },
    age(ts),
  );
}
function issueLink(key, title, props = {}) {
  return h(
    "button",
    { className: "issue-link", onClick: () => openIssue(key), ...props },
    title || key,
  );
}
function workspaceUrl(key, submission, project = selectedProject, sprint = selectedSprint) {
  const url = new URL(location.href);
  // After board readback, replace the temporary handoff hash with the usual
  // board bookmark. Leave unrelated fragments (e.g. Skip to workspace) alone.
  if (!url.search && boardBookmark.fromHash(url.hash).size) url.hash = "";
  url.search = "";
  if (project) url.searchParams.set("project", project);
  if (sprint) url.searchParams.set("sprint", sprint);
  if (view !== "board") url.searchParams.set("view", view);
  if (view === "attention" && project === selectedProject) {
    const { reason, owner, sort } = attentionFilters;
    if (reason) url.searchParams.set("reason", reason);
    if (owner) url.searchParams.set("owner", owner);
    if (sort !== "priority") url.searchParams.set("sort", sort);
  }
  if (key) {
    url.searchParams.set("issue", key);
    if (submission) url.searchParams.set("submission", submission);
  }
  return url;
}
function updateUrl({ push = false, detailEntry = null } = {}) {
  const url = workspaceUrl(detailKey, detailSubmission);
  if (url.href === location.href) return;
  if (push) history.pushState(detailEntry, "", url);
  else history.replaceState(detailKey ? history.state : null, "", url);
}
function connection(ok, text) {
  $("#connection").textContent = text;
  $("#connection-dot").classList.toggle("offline", !ok);
}
async function api(path, key = token, admin = adminSession, binding = humanBoardSession?.binding) {
  const timeout = AbortSignal.timeout(15000);
  const route = admin ? `/api/admin${path.slice("/api".length)}` : path;
  const credential = admin ? admin.key : key;
  const response = await fetch(route, {
    headers: credential ? { Authorization: `Bearer ${credential}` }
      : binding ? { "X-Workboard-Session-Binding": binding } : {},
    cache: "no-store",
    credentials: credential ? "omit" : "same-origin",
    redirect: "error",
    signal: admin ? AbortSignal.any([admin.controller.signal, timeout]) : timeout,
  });
  if (response.status === 401 || ((admin || binding) && response.status === 403)) {
    const error = new Error(
      admin ? "The activity administrator key is invalid or access is disabled."
        : key ? "This Workboard key is invalid, revoked, or disabled."
          : "Your local account session is no longer valid.",
    );
    error.unauthorized = true;
    if (!credential && binding && humanBoardSession?.binding === binding) authPrompt(error.message);
    throw error;
  }
  if (!response.ok) {
    let message = `Request failed (${response.status})`;
    try {
      const body = await response.json();
      message = body.error?.message || message;
    } catch {
      /* HTTP fallback */
    }
    throw Object.assign(new Error(message), { status: response.status });
  }
  return response.json();
}
function canCreateIssue() {
  return Boolean(canManageProjects() && selectedProject && snapshot?.project === selectedProject);
}
function boardOperator() {
  return !token && !adminSession && humanBoardSession?.role === "board_operator" ? humanBoardSession : null;
}
function canManageProjects() {
  return Boolean(boardOperator() || (token && writerAgent && !adminSession));
}
function matchesWorker(issue) {
  const name = boardOperator()?.username ?? writerAgent?.id;
  return Boolean(name && [issue.submission?.actor, issue.assignee].includes(name));
}
function syncManagementAccess() {
  const canManage = canManageProjects();
  const projectReady = Boolean(selectedProject && snapshot?.project === selectedProject);
  $("#create-issue").hidden = !canCreateIssue() || snapshot.issues.length === 0;
  $("#create-sprint-form").hidden = !projectReady;
  $("#planning-forms").hidden = !canManage;
  syncAgentRosterAccess();
  syncPrivatePlanning(projectReady);
  $("#read-only-hint").hidden = canManage || !token || Boolean(adminSession);
  $("#access-mode").textContent = canManage ? "CAN EDIT" : "READ ONLY";
  if (!adminSession) $("#observer-mode").textContent = boardOperator()
    ? `Signed in as ${boardOperator().username} · Board Operator`
    : writerAgent && token ? `Signed in as ${writerAgent.id}`
    : humanBoardSession ? `Signed in as ${humanBoardSession.username}` : "Observer mode";
}
function currentPrivateProject() {
  if (!boardOperator() || !hasSelectedSnapshot() || !Array.isArray(snapshot.project_members)) return null;
  return snapshot.projects.find((project) => project.key === selectedProject && project.visibility === "private") || null;
}
function syncPrivatePlanning(projectReady) {
  const create = $("#create-private-project-form");
  const members = $("#private-project-members-form");
  const planning = view === "planning";
  const project = planning && projectReady ? currentPrivateProject() : null;
  create.hidden = !(planning && boardOperator() && snapshot?.private_creation_enabled);
  members.hidden = !project;
  if (!create.hidden && !create.hasAttribute("data-saving")) {
    replaceOptions(create.elements.namedItem("owner"), snapshot.agents.filter((agent) => agent.active)
      .map((agent) => [agent.id, `${agent.name} (@${agent.id})`]), "Choose an active agent");
  }
  const scope = project?.key || "";
  if (!project) {
    delete members.dataset.project;
    members.reset();
    setManagementStatus(members, "");
    $("#private-project-owner").textContent = "";
    $("#private-project-members").textContent = "";
    replaceOptions(members.elements.namedItem("agent"), [], "Choose an agent");
    return;
  }
  if (members.dataset.project !== scope && !members.hasAttribute("data-saving")) {
    members.dataset.project = scope;
    members.reset();
    setManagementStatus(members, "");
  }
  const membership = snapshot.project_members;
  $("#private-project-owner").textContent = `Owner: ${project.owner} (cannot be removed)`;
  $("#private-project-members").textContent = membership.length ? `Members: ${membership.join(", ")}` : "No additional members";
  if (!members.hasAttribute("data-saving")) {
    replaceOptions(members.elements.namedItem("agent"), snapshot.agents
      .filter((agent) => agent.id !== project.owner && (agent.active || membership.includes(agent.id)))
      .map((agent) => [agent.id, `${agent.name} (@${agent.id})${membership.includes(agent.id) ? " · member" : ""}`]),
    "Choose an agent");
    for (const button of members.querySelectorAll('button[type="submit"]')) {
      button.disabled = membershipReadbacks.has(scope);
    }
  }
}
async function discoverWriter(version = authVersion) {
  const credential = token;
  if (!credential || adminSession) {
    writerAgent = null;
    writerAuthVersion = version;
    syncManagementAccess();
    return;
  }
  if (writerAuthVersion === version) return;
  let identity;
  try {
    identity = await api("/api/session", credential, false);
  } catch (error) {
    if (error.unauthorized && version === authVersion && credential === token) throw error;
    // Lack of an identity reply is not a viewer grant. Try again on refresh.
    return;
  }
  if (version !== authVersion || credential !== token) return;
  applyIdentity(identity, version);
}
function applyIdentity(identity, version) {
  if (!identity?.agent?.id && identity?.role !== "board_viewer") return;
  writerAgent = identity?.agent || null;
  writerAuthVersion = version;
  signature = "";
  syncManagementAccess();
  if (detail) renderDetail();
}
function newOperation() {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  const nonce = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return { key: `workboard-${nonce}`, firstSent: Date.now(), busy: false, accepted: false };
}
async function postCommand(command, credential, key, operator) {
  const response = await fetch(operator ? "/api/human/commands" : "/api/commands", {
    method: "POST",
    headers: {
      ...(operator ? { "X-Workboard-Session-Binding": operator.binding } : { Authorization: `Bearer ${credential}` }),
      "Content-Type": "application/json",
      "Idempotency-Key": key,
    },
    body: JSON.stringify(command),
    cache: "no-store",
    credentials: operator ? "same-origin" : "omit",
    redirect: "error",
    signal: AbortSignal.timeout(15000),
  });
  if (!response.ok) {
    let message = `Request failed (${response.status})`;
    try {
      message = (await response.json()).error?.message || message;
    } catch {
      // Keep the HTTP status fallback.
    }
    const error = new Error(message);
    error.unauthorized = response.status === 401;
    error.conflict = response.status === 409;
    error.uncertain = response.status >= 500;
    throw error;
  }
  return response.json();
}
function setManagementStatus(form, message, kind = "") {
  const sprint = form.dataset.sprintTransition;
  // A live overview can replace sprint cards while their command is pending.
  // The planning notice is outside that subtree and is cleared on context changes.
  const status = sprint !== undefined ? $("#planning-status") : form.querySelector("[data-form-status]") ||
    (form.id === "create-issue-form" ? $("#create-issue-status") : null);
  if (!status) return;
  setNotice(status, sprint === undefined ? message : `${sprint}: ${message}`, kind);
}
function setNotice(status, message, kind = "") {
  status.textContent = message;
  if (kind === "error") status.dataset.error = "true";
  else delete status.dataset.error;
  if (kind === "success") status.dataset.success = "true";
  else delete status.dataset.success;
}
async function submitManagementCommand(form, command, successMessage, targetIssue = detailKey, onSuccess) {
  if (!canManageProjects() || form.hasAttribute("data-saving")) return;
  // Match the server's UTF-8 byte limit on the value actually being sent.
  const boundedText = command.op === "comment_add" ? ["Comment", command.body] :
    ["issue_create", "issue_update"].includes(command.op) ? ["Title", command.title] : null;
  if (typeof boundedText?.[1] === "string" && new TextEncoder().encode(boundedText[1]).length > 100_000) {
    setManagementStatus(form, `${boundedText[0]} must be at most 100,000 bytes (UTF-8). Shorten the text and try again.`, "error");
    const status = form.querySelector("[data-form-status], #create-issue-status");
    if (status) { status.tabIndex = -1; status.focus(); }
    return;
  }

  const version = authVersion;
  const issueVersion = detailVersion;
  const project = selectedProject;
  const projectVersion = projectDisplayVersion;
  const credential = token;
  const operator = boardOperator();
  const target = targetIssue;
  const sameSession = () => version === authVersion && credential === token && operator === boardOperator();
  const sameScope = () => sameSession() && projectVersion === projectDisplayVersion;
  const current = () => sameScope() && project === selectedProject &&
    (!target || (target === detailKey && issueVersion === detailVersion));
  const membershipProject = ["project_member_grant", "project_member_revoke"].includes(command.op) ? command.project : null;
  if (membershipProject && membershipReadbacks.has(membershipProject)) return;
  // Once observed again, the next membership change is a new intent, never a replay.
  const identity = membershipProject ? null : JSON.stringify([operator ? `human:${operator.username}` : writerAgent.id, target || null, command]);
  const operation = (identity && operations.get(identity)) || newOperation();
  if (operation.busy || operation.accepted) {
    setManagementStatus(form, operation.busy ? "This command is already being submitted." :
      "Workboard already accepted this sprint change. Refresh to see the current state.");
    return;
  }
  if (Date.now() - operation.firstSent >= retryWindow) {
    setManagementStatus(form, "The safe retry window has ended. Verify the outcome in Workboard before proceeding.", "error");
    return;
  }
  operation.busy = true;
  if (identity) operations.set(identity, operation);
  let accepted = false;
  const retainedAction = command.op === "issue_review"
    ? form.querySelector(command.approved ? '[value="approve"]' : '[value="request_changes"]')
    : command.op === "issue_transition" ? form.querySelector('button[type="submit"]') : null;
  const editable = [...form.querySelectorAll("input, textarea, select, button[data-disable-while-submitting]")].filter((input) => !input.disabled);
  for (const input of editable) input.disabled = true;
  if (target) detailDraft++;
  form.dataset.saving = "true";
  form.setAttribute("aria-busy", "true");
  for (const button of form.querySelectorAll('button[type="submit"]')) {
    if (button === retainedAction) button.setAttribute("aria-disabled", "true");
    else button.disabled = true;
  }
  setManagementStatus(form, "Submitting once…");
  if (target) $("#reload-issue").disabled = true;
  try {
    const result = await postCommand(command, credential, operation.key, operator);
    accepted = true;
    if (membershipProject && sameSession()) {
      membershipReadbacks.set(membershipProject, operation);
      wake();
    }
    // Sprint transitions only move forward. A stale snapshot can remount the
    // previous action before readback; never send that transition a second time.
    if (command.op === "sprint_transition") operation.accepted = true;
    else operations.delete(identity);
    if (sameScope() && (command.op === "comment_add" || command.op === "issue_create")) form.reset();
    // A successful sprint write may finish after the user switches projects.
    // Clear only the saved project's draft, never the form now on screen.
    if (sameScope() && command.op === "sprint_create") sprintDrafts.delete(command.project);
    if (!current()) return;
    delete form.dataset.dirty;
    if (retainedAction) form.dataset.acceptedRevision = result.revision;
    form.dataset.saving = "readback";
    if (target) issueActionNotice = successMessage;
    setManagementStatus(form, successMessage, "success");
    if (form.id === "create-issue-form") $("#create-issue-dialog").close();
    onSuccess?.(result);
    if (target) await refreshDetail();
    if (refreshing) wake();
    else await refresh();
  } catch (error) {
    const uncertain = error.uncertain || error.name === "TimeoutError" || error.name === "AbortError" || error instanceof TypeError || error instanceof SyntaxError;
    if (!accepted && !uncertain) operations.delete(identity);
    if (error.unauthorized && sameSession()) {
      authPrompt(error.message);
      return;
    }
    if (membershipProject && uncertain && !accepted && sameSession()) {
      membershipReadbacks.set(membershipProject, operation);
      wake();
    }
    if (!current()) return;
    const message = accepted ? `${successMessage} Refresh to see the saved state.` : uncertain
      ? `${error.message} The result is unknown. ${membershipProject ? "Check the refreshed membership before choosing another change." : "Check the current state before retrying the same command in this tab."} The browser did not retry it.`
      : error.message;
    setManagementStatus(form, message, "error");
    if (target) issueActionNotice = message;
    if (target && error.conflict) await refreshDetail();
  } finally {
    operation.busy = false;
    // If another draft delays issue readback, an accepted submission's old
    // form must not appear editable while waiting to show the stored evidence.
    if (!accepted || command.op !== "issue_submit") {
      for (const input of editable) input.disabled = false;
    }
    if (form.isConnected) {
      delete form.dataset.saving;
      form.removeAttribute("aria-busy");
      for (const button of form.querySelectorAll('button[type="submit"]')) {
        // A separate draft may delay rebuilding the detail. Do not offer the
        // old revision again after a successful command.
        if (button === retainedAction) {
          if (!accepted) button.removeAttribute("aria-disabled");
        } else {
          button.disabled = accepted && (command.expected_revision !== undefined || operation.accepted);
        }
      }
    }
    if (form.id === "private-project-members-form" || form.id === "create-private-project-form") {
      syncPrivatePlanning(hasSelectedSnapshot());
    }
    $("#reload-issue").disabled = Boolean($("#detail-content form[data-saving]"));
  }
}
function authPrompt(message = "") {
  if (writerAuthVersion === authVersion) {
    attentionFilters = attentionFiltersFrom();
    if (view === "attention") {
      const url = new URL(location.href);
      for (const parameter of ["reason", "owner", "sort"]) url.searchParams.delete(parameter);
      history.replaceState(history.state, "", url);
    }
  }
  authVersion++;
  writerAgent = null;
  writerAuthVersion = -1;
  operations.clear();
  agentRosterPending = agentRosterReadback = null;
  membershipReadbacks.clear();
  $("#register-agent-form").reset();
  setNotice($("#agent-roster-status"), "");
  sprintDrafts.clear();
  issueActionNotice = "";
  if ($("#create-issue-dialog")?.open) $("#create-issue-dialog").close();
  $("#planning-tools").hidden = true;
  $("#project-link-recovery").hidden = true;
  setNotice($("#planning-status"), "");
  clearIssueCreateNotice();
  for (const id of ["create-issue-form", "create-project-form", "create-sprint-form", "create-private-project-form", "private-project-members-form"]) {
    const form = $("#" + id);
    form.reset();
    setManagementStatus(form, "");
  }
  if (adminSession) {
    adminSession.controller.abort();
    adminSession = null;
    $("#admin-activity").hidden = true;
    $("#admin-events").replaceChildren();
    $("#admin-status").textContent = "";
    $("#admin-older").hidden = true;
  }
  stopStream();
  token = "";
  managerSession = "";
  humanBoardSession = null;
  sessionStorage.removeItem("workboard-human-binding");
  syncManagementAccess();
  sessionStorage.removeItem("workboard-key");
  snapshot = null;
  signature = "";
  refreshing = false;
  $("#refresh").removeAttribute("aria-disabled");
  detailVersion++;
  detailKey = null;
  detailSubmission = null;
  detail = null;
  activityExtra = [];
  activityCursor = null;
  activityLoaded = false;
  activityPageRequest = null;
  if ($("#issue-dialog").open) $("#issue-dialog").close();
  $("#detail-content").replaceChildren();
  $("#detail-key").textContent = "";
  $("#metrics").replaceChildren();
  $("#board-summary-toggle").hidden = true;
  $("#board-summary-toggle").setAttribute("aria-expanded", "false");
  $("#board-status-jump").hidden = true;
  $("#content").hidden = false;
  $("#content").replaceChildren(
    empty(
      "Connect to your workboard",
      "Use a read-only dashboard key, an agent API key, or an activity administrator key.",
    ),
  );
  $("#project").replaceChildren(
    h("option", { value: "" }, "Connect to a project"),
  );
  $("#breadcrumb").textContent = "All work";
  $("#observer-mode").textContent = "Observer mode";
  $("#page-title").textContent = "Workboard";
  $("#page-description").textContent = "Sign in to view your workspace.";
  document.title = "Agent Workboard";
  replaceOptions($("#assignee"), [], "All agents");
  replaceOptions($("#sprint"), [], "All sprints");
  replaceOptions($("#attention-sprint"), [], "All sprints");
  $("#attention-filters").hidden = $("#attention-results").hidden = true;
  $("#error").hidden = true;
  $("#issue-count").textContent = "0";
  $("#nav-agent-count").textContent = "0";
  connection(false, "Not connected");
  $("#auth-error").textContent = message;
  $("#auth-error").hidden = !message;
  syncLocalAccountLink(boardLocationParams());
  if (!$("#auth-dialog").open) $("#auth-dialog").showModal();
}

async function loadAdminActivity(active, older = false) {
  if (!active?.ready || active !== adminSession || active.busy || (older && active.before == null)) return;
  active.busy = true;
  const status = $("#admin-status");
  $("#admin-older").disabled = true;
  status.textContent = "Loading activity…";
  try {
    const suffix = older ? `?before=${encodeURIComponent(active.before)}` : "";
    const data = await api(`/api/activity${suffix}`, "", active);
    if (active !== adminSession) return;
    const list = $("#admin-events");
    const rows = data.events.map((event) => {
      const timestamp = new Date(event.created_at * 1000).toLocaleString();
      return h("li", { className: "event" }, h("div", { className: "event-content" },
        h("div", { className: "event-summary" }, h("strong", {}, event.actor),
          ` · ${event.action}`, event.issue ? issueLink(event.issue) : null),
        h("div", { className: "event-meta" }, timestamp)));
    });
    if (older) list.append(...rows);
    else list.replaceChildren(...rows);
    active.before = data.next_before;
    active.loaded = true;
    $("#admin-older").hidden = active.before == null;
    status.textContent = list.children.length ? `${list.children.length} events shown.` : "No activity recorded yet.";
  } catch (error) {
    if (active !== adminSession) return;
    if (error.unauthorized) authPrompt(error.message);
    else status.textContent = "Could not load activity. Try refreshing.";
  } finally {
    if (active === adminSession) {
      active.busy = false;
      $("#admin-older").disabled = false;
    }
  }
}
function replaceOptions(select, values, first) {
  const previous = select.value;
  select.replaceChildren(
    h("option", { value: "" }, first),
    ...values.map(([value, text]) => h("option", { value }, text)),
  );
  if (values.some(([value]) => value === previous)) select.value = previous;
}
function updateSelectors() {
  $("#project").replaceChildren(
    ...snapshot.projects.map((p) =>
      h("option", { value: p.key }, p.visibility === "private" ? `${p.name} · Private` : `${p.key} · ${p.name}`),
    ),
  );
  if (!snapshot.projects.length)
    $("#project").append(h("option", { value: "" }, "No projects yet"));
  $("#project").value = selectedProject;
  replaceOptions(
    $("#assignee"),
    [
      [unassignedFilterValue, "Unassigned"],
      ...snapshot.agents.map((a) => [
        a.id,
        a.name + (a.active ? "" : " (inactive)"),
      ]),
    ],
    "All agents",
  );
  const sprintFilter = $("#sprint");
  const sprintOptions = snapshot.sprints.map((s) => [s.id, `${s.name} · ${s.state}`]);
  replaceOptions(sprintFilter, sprintOptions, "All sprints");
  if (selectedSprint && !hasSelectedSprint()) {
    sprintFilter.append(h("option", { value: selectedSprint, "data-unavailable": "" }, "Unavailable sprint"));
  }
  sprintFilter.value = selectedSprint;
  $("#breadcrumb").textContent =
    snapshot.projects.find((p) => p.key === selectedProject)?.name ||
    "All work";
  $("#nav-agent-count").textContent = snapshot.agents.filter(
    (a) => a.active,
  ).length;
}
// Live updates: the server pushes one event per change, and each burst of events
// triggers a single refresh. A fetch stream is used because EventSource cannot
// send the Authorization header. Polling continues as a slower safety net, and is
// the only path if the stream is unavailable.
function wake() {
  clearTimeout(wakeTimer);
  wakeTimer = setTimeout(() => {
    if (!document.hidden) refresh();
  }, 150);
}
function stopStream() {
  streamAbort?.abort();
  streamAbort = null;
  streamToken = "";
  streamProject = "";
  streamLive = false;
  clearTimeout(wakeTimer);
}
async function followEvents(project = "") {
  if (!token || token === managerSession || (streamToken === token && streamProject === project)) return;
  stopStream();
  const mine = token;
  const controller = new AbortController();
  streamAbort = controller;
  streamToken = mine;
  streamProject = project;
  const path = project ? `/api/events/stream?project=${encodeURIComponent(project)}` : "/api/events/stream";
  let delay = 1000;
  try {
    while (!controller.signal.aborted && token === mine) {
      try {
        const response = await fetch(path, {
          headers: { Authorization: `Bearer ${mine}` },
          cache: "no-store",
          credentials: "omit",
          signal: controller.signal,
        });
        // Reconcile revocation using the authoritative overview, not a stale picker.
        if (response.status === 401 || response.status === 403 || (project && response.status === 404)) {
          if (!controller.signal.aborted) wake();
          return;
        }
        if (!response.ok || !response.body) throw new Error("stream unavailable");
        streamLive = true;
        delay = 1000;
        wake(); // Cover anything that changed while disconnected.
        const reader = response.body.getReader();
        const decoder = new TextDecoder();
        let buffer = "";
        for (;;) {
          const { done, value } = await reader.read();
          if (done) {
            if (project && !controller.signal.aborted) wake();
            break;
          }
          buffer += decoder.decode(value, { stream: true });
          let end;
          while ((end = buffer.indexOf("\n\n")) >= 0) {
            const block = buffer.slice(0, end);
            buffer = buffer.slice(end + 2);
            if (/^id:/m.test(block)) wake();
          }
        }
      } catch {
        if (controller.signal.aborted) return;
      }
      streamLive = false;
      await new Promise((resolve) => setTimeout(resolve, delay));
      delay = Math.min(delay * 2, 30000);
    }
  } finally {
    if (streamAbort === controller) {
      streamAbort = null;
      streamToken = "";
      streamProject = "";
      streamLive = false;
    }
  }
}
// Keep planning drafts local to the current signed-in tab and project.
function selectProjectWithSprintDraft(next) {
  if (next === selectedProject) return;
  if (streamProject) stopStream();
  const form = $("#create-sprint-form");
  const name = form.elements.namedItem("name");
  const goal = form.elements.namedItem("goal");
  if (selectedProject) {
    if (name.value || goal.value) sprintDrafts.set(selectedProject, [name.value, goal.value]);
    else sprintDrafts.delete(selectedProject);
  }
  selectedProject = next;
  [name.value, goal.value] = sprintDrafts.get(next) || ["", ""];
  setManagementStatus(form, "");
}

function overviewPath() {
  return `/api/overview${selectedProject ? `?project=${encodeURIComponent(selectedProject)}` : ""}`;
}
function discardUnavailableProject(project) {
  // A write may still settle, but it no longer owns this view or its notices.
  projectDisplayVersion++;
  stopStream();
  snapshot = null;
  signature = "";
  activityExtra = [];
  activityCursor = null;
  activityLoaded = false;
  activityPageRequest = null;
  pendingDetail = null;
  discardUnavailableDetail();
  sprintDrafts.delete(project);
  $("#create-sprint-form").reset();
  const createDialog = $("#create-issue-dialog");
  if (createDialog.open) createDialog.close();
  const createForm = $("#create-issue-form");
  createForm.reset();
  delete createForm.dataset.dirty;
  createForm.elements.namedItem("project").value = "";
  $("#create-issue-project-context").textContent = "";
  $("#create-issue-criteria").replaceChildren();
  $("#create-issue-labels").replaceChildren();
  setManagementStatus(createForm, "");
  replaceOptions(createForm.elements.namedItem("sprint"), [], "No sprint");
  syncCreateSprintValidity();
  $("#planning-tools").hidden = true;
  clearIssueCreateNotice();
  setNotice($("#planning-status"), "");
  for (const option of $("#project").options) {
    if (option.value === project) {
      option.remove();
      break;
    }
  }
  // Leave the request scope intact for retries, not selected in the picker.
  $("#project").selectedIndex = -1;
  $("#sprint").replaceChildren(h("option", { value: "" }, "All sprints"));
  $("#attention-sprint").replaceChildren(h("option", { value: "" }, "All sprints"));
  $("#metrics").replaceChildren();
  $("#board-summary-toggle").hidden = true;
  $("#board-status-jump").hidden = true;
  $("#project-link-recovery").hidden = true;
  view = "board";
  attentionFilters = attentionFiltersFrom();
  clearFilters({ writeUrl: false });
  syncManagementAccess();
  renderProjectLoading();
  $("#breadcrumb").textContent = "Project unavailable";
  $("#updated").textContent = "Project unavailable";
  $("#content").replaceChildren(empty("The project is unavailable", "Checking for available work…"));
  updateUrl();
}
async function refresh(initial = null) {
  if ((!token && !adminSession?.ready && !humanBoardSession) || refreshing) return;
  refreshing = true;
  lastRefresh = Date.now();
  // Keep the control focusable while a background refresh is in flight.
  $("#refresh").setAttribute("aria-disabled", "true");
  const requestedProject = selectedProject;
  const requestedAuth = authVersion;
  const rosterReadback = initial ? null : agentRosterReadback;
  const membershipReadback = initial ? null : membershipReadbacks.get(requestedProject);
  try {
    await discoverWriter(requestedAuth);
    if (authVersion !== requestedAuth || selectedProject !== requestedProject) return;
    let data = initial;
    let linkedProjectUnavailable = false;
    if (!data) {
      try {
        data = await api(overviewPath());
      } catch (error) {
        // Recover only an authenticated scoped overview that was genuinely
        // missing. The unscoped endpoint renders only authorized projects.
        if (error.status !== 404 || !requestedProject || adminSession) throw error;
        if (authVersion !== requestedAuth || selectedProject !== requestedProject) return;
        discardUnavailableProject(requestedProject);
        data = await api("/api/overview");
        linkedProjectUnavailable = true;
      }
    }
    if (authVersion !== requestedAuth || selectedProject !== requestedProject)
      return;
    selectProjectWithSprintDraft(data.project || "");
    const recovery = $("#project-link-recovery");
    if (linkedProjectUnavailable) {
      recovery.dataset.project = selectedProject;
      recovery.hidden = false;
    } else if (recovery.dataset.project !== selectedProject) {
      recovery.hidden = true;
    }
    serverOffset = data.server_time * 1000 - Date.now();
    const { server_time, ...content } = data;
    const nextSignature = JSON.stringify(content);
    const older = activityPageRequest;
    if (older && older.project === data.project && older.version === authVersion &&
        snapshot?.project === data.project) {
      const oldHead = snapshot.activity.items;
      const newOldest = data.activity.items.at(-1);
      if (data.activity.next_before && newOldest && oldHead[0] && newOldest.id > oldHead[0].id)
        older.gap = true;
      for (const item of oldHead) older.head.set(item.id, item);
    }
    if (activityLoaded && snapshot)
      activityExtra = [
        ...new Map(
          [...activityExtra, ...snapshot.activity.items].map((e) => [e.id, e]),
        ).values(),
      ];
    snapshot = data;
    if (membershipReadback && membershipReadbacks.get(requestedProject) === membershipReadback &&
        data.project === requestedProject && Array.isArray(data.project_members)) {
      membershipReadbacks.delete(requestedProject);
      signature = "";
    }
    // Only an overview started after the command settled can unlock toggles.
    // Use the state it actually reports, even if another actor changed it.
    if (rosterReadback && agentRosterReadback === rosterReadback &&
        data.agents.some(({ id, active }) => id === rosterReadback.id && typeof active === "boolean")) {
      agentRosterReadback = null;
      signature = "";
    }
    if (!adminSession) {
      const privateProject = data.projects.find((project) => project.key === data.project && project.visibility === "private");
      followEvents(privateProject?.key);
    }
    $("#error").hidden = true;
    connection(true, "Live");
    $("#updated").textContent =
      `Last synced ${new Date().toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", second: "2-digit" })}`;
    if (signature !== nextSignature) {
      signature = nextSignature;
      updateSelectors();
      if ($("#create-issue-dialog").open) syncCreateSprintOptions();
      render();
    }
    updateLeases();
    if (pendingDetail) {
      const linked = pendingDetail;
      pendingDetail = null;
      if (!linked.project || linked.project === selectedProject) openLinkedIssue(linked);
    }
    if (detailKey) await refreshDetail();
    updateUrl();
  } catch (error) {
    if (authVersion !== requestedAuth || selectedProject !== requestedProject)
      return;
    if (error.unauthorized) authPrompt(error.message);
    else {
      connection(false, "Disconnected");
      const showLast = hasSelectedSnapshot();
      $("#error").textContent = showLast
        ? `Unable to sync: ${error.message}. Showing the last received data. Retrying automatically.`
        : `Unable to sync this project: ${error.message}. Retrying automatically.`;
      $("#error").hidden = false;
      const content = $("#content");
      if (showLast && content.getAttribute("aria-busy") === "true") {
        // A project switch replaced the board even though we still have this project's snapshot.
        render();
        $("#updated").textContent = "Showing last received data";
      } else if (!showLast) {
        content.setAttribute("aria-busy", "false");
        content.replaceChildren(
          empty(snapshot ? "The project is unavailable" : "The workboard is unavailable", "Check the server connection, then refresh."),
        );
      }
    }
  } finally {
    if (authVersion === requestedAuth) {
      refreshing = false;
      $("#refresh").removeAttribute("aria-disabled");
    }
  }
}
function hasSelectedSprint() {
  return snapshot.sprints.some((sprint) => sprint.id === selectedSprint);
}
function setSprintFilter(id, { writeUrl = true } = {}) {
  selectedSprint = id;
  const filter = $("#sprint");
  const unavailable = filter.querySelector("[data-unavailable]");
  if (unavailable && unavailable.value !== id) unavailable.remove();
  filter.value = id;
  if (writeUrl) updateUrl();
}
function isOpenIssue(issue) {
  return !["done", "canceled"].includes(issue.state);
}
function filteredIssues() {
  const search = $("#search").value.trim().toLowerCase();
  const assignee = $("#assignee").value;
  return snapshot.issues.filter(
    (i) =>
      (!$("#open-only").checked || isOpenIssue(i)) &&
      (!search ||
        `${i.key} ${i.title} ${i.description} ${i.labels.join(" ")} ${i.acceptance_criteria.join(" ")}`
          .toLowerCase()
          .includes(search)) &&
      (!assignee ||
        (assignee === unassignedFilterValue
          ? !i.assignee
          : i.assignee === assignee)) &&
      (!$("#kind").value || i.kind === $("#kind").value) &&
      (!selectedSprint || i.sprint === selectedSprint),
  );
}
function isWorkingIssue(issue) {
  return issue.state === "in_progress" || issue.state === "in_review";
}
function leaseExpired(issue, now) {
  return Boolean(issue.lease && issue.lease.expires_at * 1000 <= now);
}
function inactiveAssignee(issue) {
  return snapshot?.agents.some((agent) => agent.id === issue.assignee && !agent.active);
}
const inactiveAssignmentHint = "Reactivate the assignee or assign an active agent to restart work.";
function issueHandoff(issue, blocked, now) {
  const expired = leaseExpired(issue, now);
  const assignee = agentName(issue.assignee);
  const inactive = inactiveAssignee(issue);
  const owner = inactive ? `${assignee} (inactive)` : expired ? `${assignee} (last recorded)` : assignee;
  const worker = issue.state !== "in_progress" || expired || inactive ? "None"
    : issue.lease ? assignee
    : issue.assignee ? `${assignee} (no lease)` : "Unassigned";
  const canManage = canManageProjects();
  const handoff = (category, reason, actor, action = "Open issue", hint = "") =>
    ({ owner, worker, category, reason, actor, action, hint });

  if (inactive && isOpenIssue(issue))
    return handoff("inactive", "Inactive assignee", "Active board agent", canManage ? "Inspect assignment" : "Open issue", inactiveAssignmentHint);
  if (expired) return handoff("expired", "Expired claim", "Eligible agent", canManage && !boardOperator() ? "Inspect assignment" : "Open issue");
  if (blocked || issue.state === "blocked")
    return handoff("blocked", blocked ? "Unresolved dependency" : "Blocked status", issue.assignee ? assignee : "Unassigned");
  if (issue.state === "in_review" && issue.submission) {
    const review = issue.review?.submission_id === issue.submission.id ? issue.review : null;
    if (review?.approved) return handoff("closure", "Approved · awaiting closure", inactive ? "Active board agent" : assignee, canManage && !inactive ? "Mark done" : "Open submission", inactive ? inactiveAssignmentHint : "");
    if (review) return handoff("changes", "Changes requested", assignee,
      writerAgent && writerAgent.id === issue.assignee ? "Inspect requested changes" : "Open submission");
    if (issue.review) return handoff("evidence", "Review record needs verification", "Unknown", "Open submission",
      "The recorded decision references a different submission.");
    const workerCanSee = canManage && matchesWorker(issue);
    const canReview = canManage && !workerCanSee;
    return handoff(canReview ? "review-mine" : "review-other",
      workerCanSee ? "Review awaits another agent" : "Awaiting independent review", "Independent reviewer (unassigned)",
      canReview ? "Review available to you" : "Open submission");
  }
  if (issue.state === "in_review" || (issue.state === "in_progress" && !issue.lease))
    return handoff("evidence", "Evidence not submitted", assignee,
      writerAgent && writerAgent.id === issue.assignee && issue.state === "in_progress" ? "Inspect evidence form" : "Open issue");
  return handoff(null, null, isOpenIssue(issue) ? assignee : "None");
}
function handoffFields(handoff, props) {
  return h("dl", props,
    property("Accountable owner", handoff.owner),
    property("Current worker", handoff.worker),
    property("Next actor", handoff.actor));
}
function updateDetailHandoff(now) {
  const fields = $("#detail-handoff");
  if (!fields || !detail) return;
  const { owner, worker, actor, hint } = issueHandoff(detail.issue, detail.blockers.length > 0, now);
  [owner, worker, actor].forEach((value, index) => {
    const field = fields.children[index].lastElementChild;
    if (field.textContent !== value) field.textContent = value;
  });
  const notice = $("#detail-handoff-note");
  if (notice.textContent !== hint) notice.textContent = hint;
  notice.hidden = !hint;
  const inactive = Boolean(inactiveAssignee(detail.issue));
  for (const option of $("#detail-content").querySelectorAll('select[name="state"] option:is([value="done"], [value="in_progress"])')) {
    option.disabled = inactive;
  }
}
function renderMetrics(now = Date.now() + serverOffset) {
  const issues = snapshot.issues;
  const working = issues.filter(isWorkingIssue);
  const inFlight = working.filter((i) => !leaseExpired(i, now) && !inactiveAssignee(i));
  const done = issues.filter((i) => i.state === "done").length;
  const blocked = issues.filter((i) => i.state === "blocked").length;
  const expired = working.filter((i) => leaseExpired(i, now)).length;
  metricsExpired = expired;
  const busy = new Set(inFlight.filter((i) => i.state === "in_progress" && i.lease).map((i) => i.assignee).filter(Boolean));
  const metrics = [
    [
      "Total issues",
      issues.length,
      `${issues.filter((i) => i.kind === "epic").length} epics · ${issues.filter((i) => i.kind === "bug").length} bugs`,
      viewSymbols.board,
      false,
    ],
    [
      "Agents at work",
      busy.size,
      `${snapshot.agents.filter((a) => a.active).length} active agents in the workspace`,
      viewSymbols.agents,
      false,
    ],
    [
      "In flight",
      inFlight.length,
      `${blocked} blocked${expired ? ` · ${expired} expired ${expired === 1 ? "lease" : "leases"}` : " · progressing through the board"}`,
      viewSymbols.activity,
      blocked + expired > 0,
    ],
    [
      "Completed",
      done,
      `${issues.length ? Math.round((done / issues.length) * 100) : 0}% of project issues are done`,
      kindSymbols.task,
      false,
    ],
  ];
  $("#metrics").replaceChildren(
    ...metrics.map(([label, value, note, icon, attention]) =>
      h(
        "div",
        { className: "metric" },
        h(
          "div",
          { className: "metric-label" },
          label,
          h(
            "span",
            { className: "metric-symbol", "aria-hidden": "true" },
            symbol(icon),
          ),
        ),
        h("div", { className: "metric-value" }, value),
        h(
          "div",
          { className: `metric-note${attention ? " attention" : ""}` },
          note,
        ),
      ),
    ),
  );
}
function leaseNode(lease) {
  return h("div", {
    className: "lease-note",
    "data-expires": lease.expires_at,
  });
}
function updateLeases() {
  const now = Date.now() + serverOffset;
  if (hasSelectedSnapshot()) {
    const expired = snapshot.issues.filter(
      (i) => isWorkingIssue(i) && leaseExpired(i, now),
    ).length;
    if (expired !== metricsExpired) {
      renderMetrics(now);
      if (view === "attention") renderAttention(now);
    }
    if (view === "agents") {
      document.querySelectorAll(".agent-card").forEach((card) => {
        const workload = agentWorkloads.get(card);
        if (workload) updateAgentWorkload(workload, now);
      });
    }
  }
  updateDetailHandoff(now);
  document.querySelectorAll("[data-expires]").forEach((node) => {
    const seconds = Math.ceil(
      Number(node.dataset.expires) - now / 1000,
    );
    node.classList.toggle("expired", seconds <= 0);
    node.textContent =
      seconds <= 0
        ? "◷ Lease expired · awaiting recovery"
        : `◷ Lease · ${seconds >= 60 ? `${Math.floor(seconds / 60)}m ${seconds % 60}s` : `${seconds}s`} remaining`;
  });
}
function issueCard(issue) {
  // A review outcome describes the current submission, not a workflow state.
  const review = issue.review && issue.review.submission_id === issue.submission?.id ? issue.review : null;
  const reviewOutcome = issue.state !== "in_review" ? null
    : !review ? "Waiting for review"
    : review.approved ? "Approved" : "Changes requested";
  const reviewId = reviewOutcome ? `card-review-${issue.key}` : null;
  return h(
    "button",
    {
      className: "issue-card",
      onClick: () => openIssue(issue.key, {fromBoardCard: true}),
      "data-focus": issue.key,
      "aria-label": `${issue.key}: ${issue.title}`,
      "aria-describedby": reviewId,
    },
    h(
      "div",
      { className: "card-top" },
      kindBadge(issue.kind),
      h("span", { className: "mono" }, issue.key),
    ),
    h("div", { className: "card-title" }, issue.title),
    reviewOutcome ? h("span", { className: "card-review", id: reviewId }, reviewOutcome) : null,
    issue.labels.length
      ? h(
          "div",
          { className: "card-labels" },
          issue.labels.map((l) => h("span", { className: "tag" }, l)),
        )
      : null,
    h(
      "div",
      { className: "card-footer" },
      priority(issue.priority),
      h(
        "div",
        { className: "agent-mini" },
        issue.assignee ? avatar(issue.assignee) : null,
        h("span", {}, agentName(issue.assignee)),
      ),
    ),
    issue.lease ? leaseNode(issue.lease) : null,
  );
}
function jumpBoardToStatus(board, status) {
  const column = Array.from(board.children).find((item) => item.dataset.boardStatus === status);
  if (!column) return;
  board.scrollLeft += column.getBoundingClientRect().left - board.getBoundingClientRect().left;
}
function renderBoard() {
  const items = filteredIssues();
  const firstIssueActionFocused = document.activeElement?.id === "create-first-issue";
  const firstBoardRender = !$(".board");
  const nav = $("#board-status-jump");
  nav.hidden = !items.length;
  if (nav.options.length === 1) {
    nav.append(...states.map((state) => h("option", { value: state }, stateNames[state])));
  }
  for (const option of Array.from(nav.options).slice(1)) {
    const count = items.filter((item) => item.state === option.value).length;
    const label = `${stateNames[option.value]} (${count})`;
    if (option.textContent !== label) option.textContent = label;
  }
  $("#issue-count").textContent =
    `${items.length}${items.length !== snapshot.issues.length ? ` / ${snapshot.issues.length}` : ""}`;
  if (selectedSprint && !hasSelectedSprint()) {
    $("#content").replaceChildren(
      empty("Sprint unavailable", "This sprint is not available in the selected project. Choose another sprint or clear filters to show all issues."),
    );
  } else if (!snapshot.issues.length) {
    $("#content").replaceChildren(
      empty(
        "No issues yet",
        canCreateIssue()
          ? "Create an issue to start tracking work in this project."
          : "Issues will appear here when an agent or a teammate creates one.",
        viewSymbols.board,
        canCreateIssue()
          ? h("button", { id: "create-first-issue", className: "management-primary",
              type: "button", onClick: openCreateIssue }, "Create issue")
          : null,
      ),
    );
  } else if (!items.length) {
    $("#content").replaceChildren(
      empty(
        "No matching issues",
        $("#search").value.trim()
          ? (snapshot.projects.some((p) => p.key === selectedProject && p.visibility === "private")
              ? "The board filters keys, titles, descriptions, labels, and acceptance criteria. Ranked full-text search is not available for private projects. Try another search or clear the filters."
              : "The board filters keys, titles, descriptions, labels, and acceptance criteria. Use issue_search for full-text search, including comments. Try another search or clear the filters.")
          : "Try another search or clear the filters to see all project work.",
        viewSymbols.search,
      ),
    );
  } else {
    const oldScroll = $(".board")?.scrollLeft || 0;
    const focused = pendingCreatedCard || document.activeElement?.dataset.focus;
    const board = h("div", {
      className: "board",
      tabindex: "0",
      "aria-label": "Issue board, scroll horizontally for all statuses",
    });
    for (const state of states) {
      const group = items.filter((i) => i.state === state);
      group.sort(
        (a, b) =>
          ["critical", "high", "medium", "low"].indexOf(a.priority) -
          ["critical", "high", "medium", "low"].indexOf(b.priority),
      );
      board.append(
        h(
          "section",
          {
            className: "column",
            "data-board-status": state,
            "aria-label": `${stateNames[state]}, ${group.length} issues`,
          },
          h(
            "div",
            { className: "column-heading" },
            h("span", { className: `status-dot ${state}` }),
            stateNames[state],
            h("span", { className: "count" }, group.length),
          ),
          group.length
            ? group.map(issueCard)
            : h("div", { className: "column-empty" }, "No issues here"),
        ),
      );
    }
    const boardHadFocus = document.activeElement === $(".board");
    $("#content").replaceChildren(board);
    if (boardHadFocus) board.focus({ preventScroll: true });
    board.scrollLeft = oldScroll;
    if (focused) {
      const card = Array.from(board.querySelectorAll("[data-focus]"))
        .find((node) => node.dataset.focus === focused);
      if (card) {
        card.focus({ preventScroll: !pendingCreatedCard });
        pendingCreatedCard = null;
      }
    }
  }
  if (firstIssueActionFocused) {
    ($("#create-first-issue") || $(".issue-card") || $("#project"))?.focus({ preventScroll: true });
  }
  if (firstBoardRender && mobileBoard.matches) {
    const board = $(".board");
    const firstStatus = states.find((state) => items.some((item) => item.state === state));
    if (board && firstStatus && firstStatus !== states[0]) jumpBoardToStatus(board, firstStatus);
  }
  $("#clear-filters").hidden = !(
    $("#search").value ||
    $("#assignee").value ||
    $("#kind").value ||
    selectedSprint ||
    $("#open-only").checked
  );
}
function updateAgentWorkload(workload, now) {
  const { active, working, open, status, flightCount, recovery } = workload;
  const expired = working.filter((i) => leaseExpired(i, now)).length;
  if (workload.expired === expired) return;
  workload.expired = expired;
  const inFlight = active ? working.length - expired : 0;
  status.textContent = !active ? "Inactive" : inFlight ? "Working"
    : expired ? "Awaiting recovery" : "Available";
  status.classList.toggle("recovering", active && !inFlight && expired > 0);
  flightCount.textContent = inFlight;
  const recoveryNote = !active && open ? `${open} open ${open === 1 ? "assignment requires" : "assignments require"} recovery`
    : expired ? `${expired} expired ${expired === 1 ? "lease" : "leases"} · awaiting recovery` : "";
  recovery.hidden = !recoveryNote;
  recovery.textContent = recoveryNote;
}
function syncAttentionControls() {
  const hasAgent = Boolean(writerAgent && token && !adminSession);
  const roleChoices = (choices, personal, selected) => choices.flatMap(([value, label]) =>
    hasAgent || !personal.includes(value) ? [[value, label]] :
      value === selected ? [[value, "Unavailable with this key"]] : []);
  const sprintNames = new Map();
  for (const sprint of snapshot.sprints)
    sprintNames.set(sprint.name, (sprintNames.get(sprint.name) || 0) + 1);
  const sprints = snapshot.sprints.map((sprint) => [sprint.id, sprintNames.get(sprint.name) === 1
    ? sprint.name : `${sprint.name} · ${sprint.state} · ${sprint.id.slice(0, 8)}`]);
  if (selectedSprint && !hasSelectedSprint()) sprints.push([selectedSprint, "Unavailable sprint"]);
  const sync = (name, first, choices, selected) => {
    const select = $(`#attention-${name}`);
    const options = [["", first], ...choices];
    if (select.options.length !== options.length || options.some(([value, label], index) =>
      select.options[index].value !== value || select.options[index].textContent !== label)) {
      replaceOptions(select, choices, first);
    }
    select.value = selected;
  };
  const { reason, owner, sort } = attentionFilters;
  sync("sprint", "All sprints", sprints, selectedSprint);
  sync("reason", "All reasons", roleChoices(attentionReasons, ["review-mine", "review-other"], reason), reason);
  sync("owner", "All owners", roleChoices(attentionOwners, ["mine", "other"], owner), owner);
  $("#attention-sort").value = sort;
  $("#attention-reset").hidden = !(selectedSprint || reason || owner || sort !== "priority");
}
function ownerMatches(issue, owner) {
  switch (owner) {
    case "mine": return Boolean(writerAgent && issue.assignee === writerAgent.id);
    case "other": return Boolean(writerAgent && issue.assignee && issue.assignee !== writerAgent.id);
    case "assigned": return Boolean(issue.assignee);
    case "unassigned": return !issue.assignee;
    default: return true;
  }
}
function attentionEmpty(sprintUnavailable, roleUnavailable, filtered) {
  const restore = "Reset the view to see the project’s handoffs.";
  if (sprintUnavailable) return empty("This sprint is unavailable", `Choose another sprint. ${restore}`);
  if (roleUnavailable) return empty("This filter needs an active agent key", `Choose another filter. ${restore}`);
  if (filtered) return empty("No handoffs match these filters", restore);
  return empty("Nothing needs attention", "Expired claims, blockers and review handoffs for this project appear here.");
}
function renderAttention(now = Date.now() + serverOffset) {
  const content = $("#content");
  const active = document.activeElement;
  const focusedIssue = content.contains(active) ? active.dataset.attentionIssue : null;
  const blocked = new Set(snapshot.blocked_issues);
  const handoffs = snapshot.issues.filter(isOpenIssue)
    .map((issue) => ({ issue, handoff: issueHandoff(issue, blocked.has(issue.key), now) }))
    .filter(({ handoff }) => handoff.category);
  const { reason, owner, sort } = attentionFilters;
  const sprintUnavailable = selectedSprint && !hasSelectedSprint();
  const roleUnavailable = !writerAgent && (["review-mine", "review-other"].includes(reason) || ["mine", "other"].includes(owner));
  const items = sprintUnavailable || roleUnavailable ? [] : handoffs.filter(({ issue, handoff }) =>
    (!selectedSprint || issue.sprint === selectedSprint) && ownerMatches(issue, owner) &&
    (!reason || (reason === "review" ? handoff.category.startsWith("review-") : handoff.category === reason)));
  const priorityOrder = ["critical", "high", "medium", "low"];
  items.sort(({ issue: a }, { issue: b }) => {
    const difference = sort === "oldest" ? a.updated_at - b.updated_at :
      sort === "newest" ? b.updated_at - a.updated_at :
        priorityOrder.indexOf(a.priority) - priorityOrder.indexOf(b.priority);
    return difference || a.key.localeCompare(b.key, undefined, { numeric: true });
  });
  syncAttentionControls();
  const status = $("#attention-count");
  const count = `${items.length} of ${handoffs.length} project handoffs`;
  if (status.textContent !== count) status.textContent = count;
  content.replaceChildren(items.length ? h("ul", { className: "attention-list" },
    items.map(({ issue, handoff }) => {
      const submission = issue.submission?.id;
      return h("li", { className: "attention-row" },
        h("div", { className: "attention-title" },
          h("div", { className: "attention-row-context" }, h("span", { className: "mono" }, issue.key),
            sort === "priority" ? priority(issue.priority)
              : h("time", { datetime: new Date(issue.updated_at * 1000).toISOString() }, absoluteTime(issue.updated_at))),
          h("h3", {}, issue.title),
          h("p", {}, handoff.reason),
          handoff.hint ? h("p", {}, handoff.hint) : null),
        handoffFields(handoff, { className: "attention-fields" }),
        h("a", {
          className: "issue-link", href: workspaceUrl(issue.key, submission).href,
          "data-attention-issue": issue.key, "aria-label": `${handoff.action} · ${issue.key}`,
          onClick: (event) => {
            if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) return;
            event.preventDefault();
            openIssue(issue.key, { submission, push: true });
          },
        }, handoff.action));
    })) : attentionEmpty(sprintUnavailable, roleUnavailable, selectedSprint || reason || owner));
  if (focusedIssue && !active.isConnected && document.activeElement === document.body) {
    const replacement = [...content.querySelectorAll("[data-attention-issue]")]
      .find((link) => link.dataset.attentionIssue === focusedIssue);
    (replacement || $("#attention-reason")).focus({ preventScroll: true });
  }
}
function canManageAgentRoster() {
  return Boolean(boardOperator() && view === "agents" && hasSelectedSnapshot());
}
function syncAgentRosterAccess() {
  const form = $("#register-agent-form");
  $("#agent-roster-tools").hidden = !canManageAgentRoster();
  const registering = agentRosterPending?.op === "agent_register";
  for (const field of form.querySelectorAll("input, textarea")) field.readOnly = registering;
  form.querySelector("button").disabled = Boolean(agentRosterPending);
  for (const button of $("#content").querySelectorAll("[data-agent-roster-id]")) {
    button.setAttribute("aria-disabled", String(Boolean(agentRosterPending || agentRosterReadback)));
  }
}
async function submitAgentRosterCommand(command, success) {
  const changingStatus = command.op === "agent_set_active";
  if (!canManageAgentRoster() || agentRosterPending || (changingStatus && agentRosterReadback)) return;
  const operator = boardOperator();
  const current = () => boardOperator() === operator;
  // After readback, a status toggle is a new intent, not a retry of a
  // previous command that happened to request the same active value.
  const identity = changingStatus ? null : JSON.stringify(["agent-roster", operator.username, command]);
  const operation = (identity && operations.get(identity)) || newOperation();
  const status = $("#agent-roster-status");
  if (Date.now() - operation.firstSent >= retryWindow) {
    setNotice(status, "The safe retry window has ended. Check the current roster before proceeding.", "error");
    return;
  }
  if (identity) operations.set(identity, operation);
  agentRosterPending = command;
  syncAgentRosterAccess();
  setNotice(status, "Submitting once…");
  try {
    await postCommand(command, "", operation.key, operator);
    if (!current()) return;
    if (changingStatus) agentRosterReadback = command;
    else {
      operations.delete(identity);
      $("#register-agent-form").reset();
    }
    setNotice(status, success, "success");
    wake();
  } catch (error) {
    if (!current()) return;
    if (error.unauthorized) return authPrompt(error.message);
    const uncertain = error.uncertain || error.name === "TimeoutError" || error.name === "AbortError" || error instanceof TypeError || error instanceof SyntaxError;
    if (uncertain) {
      if (changingStatus) agentRosterReadback = command;
      setNotice(status, changingStatus
        ? "The result is unknown. Check the refreshed roster before choosing another status change. The browser did not retry it."
        : "The result is unknown. Check the current roster before retrying the same command in this tab. The browser did not retry it.", "error");
      wake();
    } else {
      if (identity) operations.delete(identity);
      setNotice(status, error.message, "error");
    }
  } finally {
    if (current()) {
      agentRosterPending = null;
      syncAgentRosterAccess();
    }
  }
}
function changeAgentStatus(agent) {
  if (!canManageAgentRoster() || agentRosterPending || agentRosterReadback ||
      snapshot.agents.find(({ id }) => id === agent.id)?.active !== agent.active) return;
  if (agent.active && !confirm(`Deactivate @${agent.id} across the board? Its keys will stop working and its current work leases will expire. Existing assignments and history are kept.`)) return;
  submitAgentRosterCommand({ op: "agent_set_active", id: agent.id, active: !agent.active },
    `${agent.active ? "Deactivated" : "Activated"} @${agent.id}.`);
}
function renderAgents() {
  const content = $("#content");
  const active = document.activeElement;
  const focusedIssue = content.contains(active) ? active?.dataset.agentIssue : null;
  const focusedAgent = content.contains(active) ? active?.dataset.agentRosterId : null;
  $("#issue-count").textContent = snapshot.agents.length;
  if (!snapshot.agents.length) {
    $("#content").replaceChildren(
      empty(
        "No agents registered",
        "Registered agents and their project workloads will appear here.",
        viewSymbols.agents,
      ),
    );
    if (focusedIssue) $('[data-view="agents"]')?.focus({ preventScroll: true });
    return;
  }
  content.replaceChildren(
    h(
      "div",
      { className: "agent-grid" },
      snapshot.agents.map((agent) => {
        const assigned = snapshot.issues.filter((i) => i.assignee === agent.id);
        const working = assigned.filter(isWorkingIssue);
        const open = assigned.filter(isOpenIssue);
        const status = h("span", { className: `agent-status${agent.active ? "" : " inactive"}` });
        const flightCount = h("strong");
        const recovery = h("div", { className: "lease-note expired", hidden: true });
        const card = h(
          "article",
          { className: "agent-card" },
          h(
            "div",
            { className: "agent-heading" },
            avatar(agent.id),
            h(
              "div",
              {},
              h("h3", {}, agent.name),
              h("div", { className: "mono" }, agent.id),
            ),
            status,
          ),
          h(
            "div",
            { className: "capabilities" },
            agent.capabilities.length
              ? agent.capabilities.map((c) =>
                  h("span", { className: "tag" }, c),
                )
              : h("span", { className: "muted" }, "No capabilities listed"),
          ),
          h(
            "div",
            { className: "workload" },
            h("div", {}, flightCount, "in flight"),
            ...[
              [open.length, "open"],
              [assigned.filter((i) => i.state === "done").length, "done"],
            ].map(([n, label]) => h("div", {}, h("strong", {}, n), label)),
          ),
          recovery,
          h(
            "div",
            { className: "agent-issues" },
            open
              .slice(0, 6)
              .map((i) => issueLink(i.key, `${i.key} · ${i.title}`, { "data-agent-issue": i.key })),
            open.length > 6
              ? h(
                  "button",
                  {
                    className: "text-button",
                    onClick: () => {
                      clearFilters();
                      $("#assignee").value = agent.id;
                      $("#open-only").checked = true;
                      setView("board");
                      $("#main").focus();
                    },
                  },
                  `View all ${open.length} open issues`,
                )
              : null,
          ),
        );
        if (canManageAgentRoster()) card.append(h("button", {
          type: "button",
          className: "management-secondary",
          "data-agent-roster-id": agent.id,
          "aria-disabled": String(Boolean(agentRosterPending || agentRosterReadback)),
          onClick: () => changeAgentStatus(agent),
        }, agent.active ? "Deactivate agent" : "Activate agent"));
        agentWorkloads.set(card, { active: agent.active, working, open: open.length, status, flightCount, recovery });
        return card;
      }),
    ),
  );
  if ((focusedIssue || focusedAgent) && !active.isConnected && document.activeElement === document.body) {
    const replacement = focusedIssue
      ? [...content.querySelectorAll("[data-agent-issue]")].find((link) => link.dataset.agentIssue === focusedIssue)
      : [...content.querySelectorAll("[data-agent-roster-id]")].find((button) => button.dataset.agentRosterId === focusedAgent);
    (replacement || $('[data-view="agents"]'))?.focus({ preventScroll: true });
  }
}
const actionNames = {
  issue_created: "created an issue",
  issue_updated: "updated an issue",
  issue_assigned: "changed an assignment",
  issue_transitioned: "moved an issue",
  issue_claimed: "claimed work",
  claim_renewed: "renewed a lease",
  claim_released: "released work",
  claim_expired: "recovered an expired lease",
  claim_invalidated: "expired a lease during an agent roster change",
  comment_added: "added a comment",
  link_added: "linked issues",
  link_removed: "removed a link",
  project_created: "created a project",
  private_project_created: "created a private project",
  project_member_granted: "granted private project access",
  project_member_revoked: "revoked private project access",
  agent_registered: "registered an agent",
  agent_active_changed: "changed agent availability",
  sprint_created: "created a sprint",
  sprint_transitioned: "updated a sprint",
  api_key_created: "issued an API key",
  api_key_revoked: "revoked an API key",
};
function eventNode(event) {
  const summary = h(
    "div",
    { className: "event-summary" },
    h("strong", {}, agentName(event.actor)),
    ` ${actionNames[event.action] || event.action.replaceAll("_", " ")}`,
  );
  const meta = h("div", { className: "event-meta" });
  if (event.issue) meta.append(issueLink(event.issue));
  if (event.data?.state) meta.append(stateBadge(event.data.state));
  meta.append(h("span", {}, `Event #${event.id}`));
  const body =
    event.action === "comment_added" ? event.data?.body : event.data?.title;
  return h(
    "article",
    { className: "event" },
    avatar(event.actor),
    h(
      "div",
      { className: "event-content" },
      summary,
      meta,
      body ? h("div", { className: "event-payload" }, body) : null,
    ),
    timeNode(event.created_at),
  );
}
function mergedEvents() {
  const map = new Map(
    [...activityExtra, ...snapshot.activity.items].map((e) => [e.id, e]),
  );
  return [...map.values()].sort((a, b) => b.id - a.id);
}
function renderActivity() {
  const events = mergedEvents();
  $("#issue-count").textContent = events.length;
  if (!events.length) {
    $("#content").replaceChildren(
      empty(
        "No activity yet",
        "Claims, updates, comments and state changes will appear here as agents work.",
        viewSymbols.activity,
      ),
    );
    return;
  }
  const nodes = [
    h("div", { className: "activity-list" }, events.map(eventNode)),
  ];
  const before = activityLoaded
    ? activityCursor
    : snapshot.activity.next_before;
  if (before)
    nodes.push(
      h(
        "button",
        {
          className: "load-more",
          disabled: Boolean(activityPageRequest),
          onClick: async (event) => {
            if (activityPageRequest || snapshot?.project !== selectedProject) return;
            event.currentTarget.disabled = true;
            const request = { project: selectedProject, version: authVersion, gap: false,
              head: new Map(snapshot.activity.items.map((item) => [item.id, item])) };
            activityPageRequest = request;
            const current = () => activityPageRequest === request && request.version === authVersion &&
              request.project === selectedProject && view === "activity";
            try {
              const page = await api(
                `/api/activity?project=${encodeURIComponent(request.project)}&before=${before}`,
              );
              if (!current()) return;
              if (request.gap) {
                activityExtra = [];
                activityCursor = null;
                activityLoaded = false;
                handleError(new Error("Activity changed too quickly to combine history safely. Start again with Load earlier activity."));
                return;
              }
              activityExtra = [...new Map([
                ...activityExtra.map((item) => [item.id, item]),
                ...request.head,
                ...page.items.map((item) => [item.id, item]),
              ]).values()];
              activityCursor = page.next_before;
              activityLoaded = true;
            } catch (error) {
              if (current()) handleError(error);
            } finally {
              if (activityPageRequest === request) {
                const stillViewing = current();
                activityPageRequest = null;
                if (stillViewing) renderActivity();
              }
            }
          },
        },
        "Load earlier activity",
      ),
    );
  $("#content").replaceChildren(...nodes);
}
function handleError(error) {
  if (error.unauthorized) authPrompt(error.message);
  else {
    $("#error").hidden = false;
    $("#error").textContent = error.message;
  }
}
function hasSelectedSnapshot() {
  return Boolean(snapshot && (snapshot.project || "") === selectedProject);
}
function renderProjectLoading() {
  $("#breadcrumb").textContent = snapshot?.projects.find((project) => project.key === selectedProject)?.name
    || selectedProject || "All work";
  $("#updated").textContent = "Waiting for selected project";
  $("#error").hidden = true;
  $("#metrics").hidden = $("#section-heading").hidden = true;
  $("#attention-filters").hidden = $("#attention-results").hidden = true;
  $("#content").setAttribute("aria-busy", "true");
  $("#content").replaceChildren(empty("Switching projects", "Loading the latest work…"));
}
function render() {
  if (!hasSelectedSnapshot()) return;
  syncManagementAccess();
  renderMetrics();
  document.querySelectorAll("[data-view]").forEach((b) => {
    b.classList.toggle("selected", b.dataset.view === view);
    if (b.dataset.view === view) b.setAttribute("aria-current", "page");
    else b.removeAttribute("aria-current");
  });
  const names = {
    board: [
      "Issue board",
      "A clear view of what your agents are building.",
      "All issues",
      "Grouped by status",
    ],
    attention: [
      "Needs attention",
      "Find unresolved issues and see who can take the next step.",
      "Open handoffs",
      "",
    ],
    agents: [
      "Agents",
      "The team behind the work. Workloads shown for this project.",
      "Your agents",
      "Availability is based on project assignments",
    ],
    activity: [
      "Activity",
      "Every handoff, claim, and milestone in one place.",
      "Project activity",
      "Newest first · updates live",
    ],
    planning: [
      "Projects & sprints",
      "Plan work in the selected project. Switch projects in the sidebar.",
      "Project sprints",
      "Planned · active · completed",
    ],
  };
  const globalActivity = !!adminSession && view === "activity";
  const [title, description, section, note] = globalActivity
    ? ["All-agent activity", "Recorded Workboard events across all agents and projects.", "", ""]
    : names[view];
  $("#page-title").textContent = title;
  document.title = `${title} · Agent Workboard`;
  $("#page-description").textContent = description;
  $("#section-title").replaceChildren(
    document.createTextNode(`${section} `),
    $("#issue-count"),
  );
  $("#section-note").textContent = note;
  $("#filters").hidden = view !== "board";
  const showAttentionFilters = view === "attention" && Boolean(snapshot.projects.length);
  $("#attention-filters").hidden = $("#attention-results").hidden = !showAttentionFilters;
  $("#section-note").hidden = view === "attention";
  $("#issue-count").hidden = view === "attention";
  $("#issue-create-notice").hidden = view !== "board" || !$("#issue-create-notice").textContent;
  $("#planning-tools").hidden = view !== "planning";
  $("#section-heading").hidden = $("#content").hidden = globalActivity;
  $("#metrics").hidden = globalActivity || view === "attention";
  $(".heading-note").hidden = globalActivity;
  $("#board-summary-toggle").hidden = view !== "board" || !snapshot.issues.length;
  if (view !== "board") $("#board-status-jump").hidden = true;
  $("#admin-activity").hidden = !globalActivity;
  $("#content").setAttribute("aria-busy", "false");
  if (globalActivity) {
    if (!adminSession.loaded) loadAdminActivity(adminSession);
  } else if (view === "planning") {
    renderPlanning();
  } else if (view === "agents") {
    renderAgents();
  } else if (!snapshot.projects.length) {
    const showFirstProject = view === "board" && canManageProjects();
    const firstProjectWasFocused = document.activeElement?.id === "create-first-project";
    const firstProject = showFirstProject
      ? h("button", { id: "create-first-project", className: "management-primary",
          type: "button", onClick: () => {
            setView("planning");
            $("#create-project-form input[name=key]").focus();
          } }, "Create your first project")
      : null;
    $("#content").replaceChildren(
      empty(
        "Your workspace is ready",
        showFirstProject ? "Create a project before adding your first issue."
          : "Work will appear here when someone with an active agent key creates a project.",
        viewSymbols.board,
        firstProject,
      ),
    );
    if (firstProjectWasFocused) firstProject?.focus({ preventScroll: true });
    $("#issue-count").textContent = "0";
  } else if (view === "board") renderBoard();
  else if (view === "attention") renderAttention();
  else renderActivity();
  updateLeases();
}
function renderPlanning() {
  const { project, sprints, projects, issues } = snapshot;
  const current = projects.find((item) => item.key === project);
  $("#issue-count").textContent = sprints.length;
  const summary = current ? h("p", { className: "prose" }, `${current.key} · ${current.name}`, current.description ? ` — ${current.description}` : "") : null;
  const labels = { planned: "Planned", active: "Active", completed: "Completed" };
  const counts = new Map();
  for (const issue of issues) {
    if (issue.sprint && !["done", "canceled"].includes(issue.state)) {
      counts.set(issue.sprint, (counts.get(issue.sprint) || 0) + 1);
    }
  }
  const active = sprints.find((sprint) => sprint.state === "active");
  const cards = sprints.map((sprint) => {
    const open = counts.get(sprint.id) || 0;
    const next = sprint.state === "planned" ? "active" : sprint.state === "active" ? "completed" : null;
    const reason = next === "completed" && open ? "Finish or move open issues before completing." :
      next === "active" && active ? "Complete the active sprint first." : "";
    const form = canManageProjects() && next ? h("form", {
      className: "management-form",
      "data-sprint-transition": sprint.name,
      onSubmit: (event) => {
        event.preventDefault();
        if (reason) return;
        submitManagementCommand(event.currentTarget,
          { op: "sprint_transition", id: sprint.id, state: next }, `${labels[next]}.`, null);
      },
    }, reason ? h("p", { className: "muted prose" }, reason) : null,
      h("button", { type: "submit", className: "management-secondary", disabled: Boolean(reason) }, next === "active" ? "Start sprint" : "Complete sprint")) : null;
    return h("article", { className: "management-panel", "aria-label": sprint.name },
      h("h3", {}, sprint.name), h("p", {}, labels[sprint.state]),
      h("p", { className: "muted prose" }, `${open} open ${open === 1 ? "issue" : "issues"}`),
      sprint.goal ? h("p", { className: "prose" }, sprint.goal) : null,
      h("button", { className: "text-button", type: "button", onClick: () => {
        clearFilters({ writeUrl: false });
        setSprintFilter(sprint.id, { writeUrl: false });
        setView("board");
        $("#main").focus();
      } }, "View issues in sprint"), form);
  });
  $("#content").replaceChildren(...[summary, cards.length ? h("div", { className: "management-grid" }, cards) :
    empty(current ? "No sprints yet" : "No projects yet", current ? "Plan a sprint to organize issues in this project." : "Create a project to start planning.")].filter(Boolean));
}
function setView(next) {
  const changed = view !== next;
  view = next;
  render();
  updateUrl({ push: changed });
}
function property(label, value) {
  return h(
    "div",
    { className: "property" },
    h("dt", {}, label),
    h("dd", {}, value),
  );
}
function detailSection(label, content) {
  return h(
    "section",
    { className: "detail-section" },
    h("h3", {}, label),
    content,
  );
}
function artifactUrl(reference) {
  if (!/^https?:\/\/[^/\\]/i.test(reference) || /[\u0000-\u0020\u007f\\]/.test(reference)) return null;
  try {
    const url = new URL(reference);
    return (url.protocol === "http:" || url.protocol === "https:") &&
      url.hostname && !url.username && !url.password ? url.href : null;
  } catch {
    return null;
  }
}
function submittedEvidence(items, { link = true } = {}) {
  if (!items?.length) return h("p", { className: "muted prose" }, "No evidence references recorded.");
  return h("ul", { className: "evidence-list" }, items.map(({ reference, summary }) => {
    const href = link ? artifactUrl(reference) : null;
    return h("li", {},
      h("p", { className: "prose" }, summary),
      h("code", { className: "evidence-reference" }, reference),
      href ? h("a", {
        href, target: "_blank", rel: "noopener noreferrer",
        "aria-label": `Open artifact: ${summary} (opens in new tab)`,
      }, "Open artifact") : null,
    );
  }));
}
function submittedCriteria(submission) {
  const criteria = submission.issue_snapshot?.acceptance_criteria;
  if (!Array.isArray(criteria)) return h("p", { className: "muted prose" }, "Submitted criteria unavailable.");
  if (!criteria.length) return h("p", { className: "muted prose" }, "No criteria were submitted.");
  return h("ul", { className: "criteria" }, criteria.map((criterion) => h("li", {}, criterion)));
}
function artifactFiles(artifact) {
  return h("ul", { className: "evidence-list" }, artifact.files.map((file) => h("li", {},
    h("p", {}, h("code", { className: "evidence-reference" }, file.path)),
    h("p", {}, "SHA-256 ", h("code", { className: "evidence-reference" }, file.sha256)))));
}
function artifactChanged(current, earlier) {
  if (!current || !earlier) return Boolean(current) !== Boolean(earlier);
  if (current.version !== earlier.version || current.files.length !== earlier.files.length) return true;
  const earlierDigests = new Map(earlier.files.map(({ path, sha256 }) => [path, sha256]));
  return current.files.some(({ path, sha256 }) => earlierDigests.get(path) !== sha256);
}
function submissionIdentity(submission) {
  return h("div", {},
    h("p", { className: "prose" }, `${submission.actor} · revision ${submission.revision}: ${submission.summary}`),
    h("p", { className: "muted prose submission-id" }, "Submission ID ", h("code", {}, submission.id)));
}
function submissionRecord(submission, { link = true } = {}) {
  const artifact = submission.artifact;
  return h("div", { className: "single-submission" },
    submissionIdentity(submission),
    h("h4", {}, "Submitted criteria"),
    submittedCriteria(submission),
    submittedEvidence(submission.evidence, { link }),
    artifact ? h("div", {},
      h("h4", {}, `Submitted artifact identity · version ${artifact.version}`),
      h("p", { className: "prose" }, "The worker supplied these paths and SHA-256 digests."),
      artifactFiles(artifact)) : null,
    h("details", {}, h("summary", {}, "Submitted issue snapshot"),
      h("pre", { className: "metadata" }, JSON.stringify(submission.issue_snapshot, null, 2))));
}
function historyIncomplete() {
  return Boolean(detail.activity.next_before || detail.activity.gaps?.length);
}
function comparisonRow(title, current, earlier, changed = false) {
  return h("div", { className: "comparison-row" },
    h("h4", {}, title, changed ? h("span", { className: "comparison-change" }, "Changed") : null),
    h("dl", { className: "comparison-pair" },
      h("div", { "data-comparison-side": "current" }, h("dt", {}, "Current"), h("dd", {}, current)),
      h("div", { "data-comparison-side": "earlier" }, h("dt", {}, "Earlier"), h("dd", {}, earlier))));
}
function submissionComparison(issue) {
  const current = issue.submission;
  const previousPanel = $("#submission-comparison");
  const sameSubmission = previousPanel?.dataset.submissionId === current.id;
  const expanded = sameSubmission && previousPanel.open;
  const previousSelection = sameSubmission ? previousPanel.querySelector("select")?.value : null;
  const earlier = new Map();
  const reviews = new Map();
  for (const event of detail.activity.items) {
    const submission = event.action === "evidence_submitted" && event.data?.submission;
    if (submission?.id && submission.id !== current.id) earlier.set(submission.id, submission);
    const review = event.action === "review_recorded" && event.data?.review;
    if (review?.submission_id) reviews.set(review.submission_id, review);
  }
  const submissions = [...earlier.values()].sort((a, b) => b.revision - a.revision);
  const incomplete = historyIncomplete();
  if (!submissions.length && !incomplete && !sameSubmission) return null;
  const selected = earlier.get(previousSelection) || submissions[0];
  const content = h("div", { id: "submission-comparison-content" });
  const comparison = h("details", {
    id: "submission-comparison", open: expanded, "data-submission-id": current.id, "data-has-pair": Boolean(selected),
    onToggle: () => {
      if (comparison.open && !content.hasChildNodes()) draw();
    },
  }, h("summary", { id: "submission-comparison-toggle" }, "Compare submissions"), content);
  function draw() {
    const pairs = h("div", {});
    const label = "Earlier submission";
    const picker = submissions.length ? managementField(label, h("select", {
      id: "submission-comparison-select",
      "aria-label": label,
      onChange: (event) => showPair(earlier.get(event.currentTarget.value)),
    }, submissions.map((item) => {
      const review = reviews.get(item.id);
      return h("option", { value: item.id, selected: item.id === selected?.id },
        `Revision ${item.revision}${review ? (review.approved ? " · Approved" : " · Changes requested") : ""}`);
    }))) : h("p", { className: "muted prose" }, incomplete
      ? "No earlier submissions are loaded." : "No earlier submission was found.");
    if (selected) showPair(selected);
    const paging = incomplete ? h("div", { className: "comparison-history" },
      h("p", { className: "muted prose" }, "Only loaded submissions are listed. Earlier records may be missing."),
      detailPaging("events", detail.activity, true)) : null;
    content.replaceChildren(...[
      picker,
      paging,
      pairs,
    ].filter(Boolean));

    function showPair(item) {
      const review = issue.review?.submission_id === current.id ? issue.review : null;
      const earlierReview = reviews.get(item.id);
      const noReview = (message = "No independent review was recorded for this submission.") =>
        h("p", { className: "muted prose" }, message);
      const changed = (a, b) => JSON.stringify(a) !== JSON.stringify(b);
      const currentCriteria = current.issue_snapshot?.acceptance_criteria;
      const earlierCriteria = item.issue_snapshot?.acceptance_criteria;
      const earlierIdentity = submissionIdentity(item);
      earlierIdentity.append(h("a", {
        className: "issue-link", id: "submission-comparison-earlier",
        href: workspaceUrl(issue.key, item.id).href,
        onClick: (event) => {
          if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
          event.preventDefault();
          openIssue(issue.key, { submission: item.id, push: true, fromHistoryRecord: true });
        },
      }, "Open earlier submission"));
      const files = (artifact) => artifact ? h("div", {},
        h("p", { className: "muted prose" }, `Manifest version ${artifact.version}`), artifactFiles(artifact)) :
        h("p", { className: "muted prose" }, "No artifact manifest was recorded.");
      pairs.replaceChildren(
        comparisonRow("Review decision", review ? recordedReview(review, false) : noReview(),
          earlierReview ? recordedReview(earlierReview, false) : noReview(incomplete
            ? "The loaded history has no decision for this submission. Check earlier history."
            : undefined)),
        h("p", { className: "comparison-source prose" },
          "Workboard records reviewer decisions and worker evidence. External checks and artifact bytes require independent verification."),
        comparisonRow("Submission", submissionIdentity(current), earlierIdentity),
        comparisonRow("Submitted criteria", submittedCriteria(current), submittedCriteria(item),
          Array.isArray(currentCriteria) && Array.isArray(earlierCriteria) && changed(currentCriteria, earlierCriteria)),
        comparisonRow("Evidence references", submittedEvidence(current.evidence),
          submittedEvidence(item.evidence, { link: false }), changed(current.evidence, item.evidence)),
        comparisonRow("Worker-reported artifact identity", files(current.artifact), files(item.artifact),
          artifactChanged(current.artifact, item.artifact)));
    }
  }
  if (expanded) draw();
  return comparison;
}
function earlierSubmissionView() {
  return Boolean(detailSubmission && detailSubmission !== detail.issue.submission?.id);
}
function earlierSubmissionRecord() {
  const { activity } = detail;
  const historical = activity.items.find((event) => event.action === "evidence_submitted" &&
    event.data?.submission?.id === detailSubmission)?.data.submission;
  const decision = activity.items.find((event) => event.action === "review_recorded" &&
    event.data?.review?.submission_id === detailSubmission)?.data;
  const incomplete = historyIncomplete();
  const partial = incomplete && (!historical || !decision);
  const message = historical ? "This submission has been superseded."
    : partial ? "This submission is no longer current. Browse issue history for earlier records."
    : "This submission is unavailable in this issue’s history.";
  return h("div", { "data-history-partial": partial },
    h("p", { className: "prose", role: "status" }, message),
    historical ? submissionRecord(historical, { link: false }) : null,
    historical ? h("div", {},
      h("h4", {}, `Independent review of submission revision ${historical.revision}`),
      decision ? recordedReview(decision.review) : h("p", { className: "muted prose" }, incomplete
        ? "Load earlier issue history to check for a decision on this submission."
        : "No independent review was recorded for this submission.")) : null);
}
function recordedReview(review, includeSource = true) {
  return h("div", {},
    h("p", { className: "prose" }, `${review.actor}: ${review.approved ? "Approved" : "Changes requested"}. ${review.note}`),
    includeSource ? h("p", { className: "muted prose" }, "Review record only. Workboard does not verify external outcomes.") : null);
}
function childSubmissionLink(issue, submission) {
  const label = `Submission revision ${submission.revision}`;
  return h("a", {
    className: "issue-link",
    href: workspaceUrl(issue.key, submission.id, issue.project),
    "aria-label": `${issue.key} · ${label}`,
    onClick: (event) => {
      if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
      event.preventDefault();
      openIssue(issue.key, { submission: submission.id, push: true, fromHistoryRecord: true });
    },
  }, label);
}
function childIssuesSection(issue, children) {
  const parentReviewer = issue.submission && issue.review?.submission_id === issue.submission.id
    ? issue.review.actor : null;
  const section = detailSection("Child issues", h("ul", { className: "child-issues" },
    children.map((child) => {
      const submission = child.submission;
      const review = submission && child.review?.submission_id === submission.id ? child.review : null;
      const files = submission?.artifact?.files.length;
      return h("li", { "data-child-issue": child.key },
        h("div", { className: "child-issue-heading" },
          stateBadge(child.state), issueLink(child.key, `${child.key} · ${child.title}`)),
        h("dl", { className: "child-issue-evidence" },
          property("Assigned to", child.assignee || "Unassigned"),
          property("Current submission", submission
            ? h("span", {}, childSubmissionLink(child, submission), ` by ${submission.actor}`)
            : "No current submission"),
          submission ? property("Artifact manifest", files
            ? `${files} ${files === 1 ? "file" : "files"} reported` : "No manifest submitted") : null,
          submission ? property("Review", review
            ? `${review.approved ? "Approved" : "Changes requested"} by ${review.actor}`
            : "No decision for this submission") : null),
        parentReviewer && submission?.actor === parentReviewer ? h("p", { className: "muted prose" },
          `Parent reviewer ${parentReviewer} also authored this child’s current submission.`) : null);
    })));
  section.id = "child-issues";
  return section;
}
function childIssueReadingFocus(active, nodes) {
  const section = active?.closest("#child-issues");
  if (!section) return null;
  const child = active.closest("[data-child-issue]")?.dataset.childIssue;
  const next = nodes.find((node) => node.id === section.id);
  if (!next) return nodes.find((node) => node.id === "detail-title");
  const row = [...next.querySelectorAll("[data-child-issue]")].find((item) => item.dataset.childIssue === child);
  if (!row) return next.querySelector("h3");
  const link = row.querySelector("a[href]");
  return link && active.matches("a[href]") && link.href === active.href
    ? link : row.querySelector("button");
}
function earlierSubmissionSection(issue) {
  const section = detailSection("Earlier submission", h("div", {},
    issueActionNotice ? h("p", { className: "management-status", role: "status" }, issueActionNotice) : null,
    h("p", { id: "earlier-issue-status", className: "muted prose" }, `Current issue status: ${stateNames[issue.state]}.`),
    h("p", { className: "management-readonly" }, "Read-only access. Open the current issue to take action."),
    earlierSubmissionRecord(),
    h("button", {
      className: "issue-link",
      onClick: () => openIssue(issue.key, { submission: issue.submission?.id, push: true, fromHistoryRecord: true }),
    }, issue.submission ? "View current submission" : "View current issue")));
  section.id = "linked-submission";
  section.querySelector("h3").setAttribute("aria-describedby", "earlier-issue-status");
  return section;
}
function commentHistory() {
  const items = detail.comments.items;
  return h(
    "div",
    { id: "issue-comments" },
    items.length
      ? items.map((c) =>
          h(
            "article",
            { className: "comment" },
            h(
              "div",
              { className: "comment-header" },
              agentName(c.actor),
              timeNode(c.created_at),
            ),
            h("div", { className: "prose" }, c.body),
          ),
        )
      : h("p", { className: "muted prose" }, "No comments yet."),
    detailPaging("comments", detail.comments),
  );
}
function commentsContent() {
  return h("div", {}, commentHistory(),
    canManageProjects()
      ? h(
          "form",
          {
            className: "management-form management-panel",
            onSubmit: (event) => {
              event.preventDefault();
              const form = event.currentTarget;
              submitManagementCommand(
                form,
                { op: "comment_add", key: detail.issue.key, body: form.elements.namedItem("body").value },
                "Comment added.",
              );
            },
          },
          h("h4", {}, "Add a comment"),
          managementField("Comment", h("textarea", { name: "body", required: true, rows: 4, "aria-label": "Comment" })),
          h("p", { className: "management-status", "data-form-status": "", role: "status", "aria-live": "polite" }),
          h("div", { className: "management-actions" }, h("button", { type: "submit", className: "management-primary" }, "Add comment")),
        )
      : null,
  );
}
function issueHistoryEvent(event) {
  const row = eventNode(event);
  const content = row.querySelector(".event-content");
  if (event.action === "evidence_submitted" && event.data?.submission) {
    const submission = event.data.submission;
    content.append(h("details", { className: "event-payload" },
      h("summary", {}, `Submission record · revision ${submission.revision}`),
      h("p", { className: "prose" }, submission.summary),
      h("p", { className: "muted prose" }, `Submission ID: ${submission.id}`),
      h("ul", {}, (submission.evidence ?? []).map(({ reference, summary }) =>
        h("li", {}, h("p", { className: "prose" }, summary), h("code", {}, reference)))),
    ));
  } else if (event.action === "review_recorded" && event.data?.review) {
    const review = event.data.review;
    content.append(h("details", { className: "event-payload" },
      h("summary", {}, `Review record · ${review.approved ? "Approved" : "Changes requested"}`),
      h("p", { className: "prose" }, review.note),
      h("p", { className: "muted prose" }, `Submission ID: ${review.submission_id}`),
    ));
  }
  return row;
}

function issueHistory() {
  // The earlier submission panel already presents its exact audit records.
  return h("div", { id: "issue-events" }, earlierSubmissionView() ? null : detail.activity.items.map(issueHistoryEvent),
    detailPaging("events", detail.activity));
}
function comparisonFocusId() {
  const active = document.activeElement;
  return active?.closest("#submission-comparison") ? active.id || "submission-comparison-toggle" : null;
}
function detailPaging(type, page, inComparison = false) {
  const gap = page.gaps?.[0];
  if (gap) {
    return [
      h("p", { role: "status", className: "muted prose" },
        "Live updates may have skipped entries. Check for earlier updates to fill in this list."),
      detailMore(type, "Check for earlier updates", gap, inComparison),
    ];
  }
  if (!page.next_before) return null;
  return detailMore(type, type === "events" ? "Load earlier history" : "Load earlier comments", null, inComparison);
}
function detailMore(type, label, gap, inComparison) {
  const field = type === "events" ? "activity" : "comments";
  const container = type === "events" ? "#issue-events" : "#issue-comments";
  const pagingSource = inComparison ? "#submission-comparison-content" : container;
  const pagingControls = type === "events"
    ? "#issue-events .load-more, #submission-comparison-content .load-more" : "#issue-comments .load-more";
  return h(
    "button",
    {
      id: inComparison ? "submission-comparison-load" : null,
      className: "load-more",
      disabled: detailPageRequests.get(field)?.version === detailVersion,
      onClick: async (event) => {
        const button = event.currentTarget;
        if (detailPageRequests.get(field)?.version === detailVersion) return;
        const request = {
          key: detailKey, version: detailVersion,
          cursor: gap?.before ?? detail[field].next_before, through: gap?.through,
        };
        const ownsFocus = document.activeElement === button;
        const current = () => detailVersion === request.version && detailKey === request.key && detail;
        const announce = (message) => $(pagingSource)?.querySelector(".load-more")?.after(
          h("p", { className: "prose", role: "status", "data-pagination-status": "" }, message));
        detailPageRequests.set(field, request);
        $(pagingSource)?.querySelector("[data-pagination-status]")?.remove();
        document.querySelectorAll(pagingControls).forEach((control) => { control.disabled = true; });
        try {
          const data = await api(
            `/api/issues/${encodeURIComponent(request.key)}/${type}?before=${request.cursor}`,
          );
          if (!current()) return;
          const page = detail[field];
          const currentList = $(container);
          const matchingGap = gap && page.gaps?.find((candidate) =>
            candidate.before === request.cursor && candidate.through === request.through);
          if (gap ? !matchingGap : page.next_before !== request.cursor) {
            announce(page.next_before ? "The list changed while loading. Use the earlier-page control to continue." :
              "The list changed while loading. There is no earlier page for this list.");
            return;
          }
          page.items = [...new Map([...page.items, ...data.items].map((item) => [item.id, item])).values()]
            .sort((a, b) => b.id - a.id);
          if (matchingGap) {
            const replacement = data.next_before && data.next_before > matchingGap.through
              ? { before: data.next_before, through: matchingGap.through } : null;
            page.gaps = page.gaps.flatMap((candidate) =>
              candidate !== matchingGap ? [candidate] : replacement ? [replacement] : []);
          } else {
            page.next_before = data.next_before;
          }
          const focused = document.activeElement === $(pagingSource)?.querySelector(".load-more") ||
            (ownsFocus && document.activeElement === document.body);
          const compareFocus = comparisonFocusId();
          detailPageRequests.delete(field);
          const next = type === "events" ? issueHistory() : commentHistory();
          currentList?.replaceWith(next);
          if (type === "events") {
            $("#linked-submission [data-history-partial]")?.replaceWith(earlierSubmissionRecord());
            const comparison = $("#submission-comparison");
            if (comparison) comparison.replaceWith(submissionComparison(detail.issue));
          }
          if (inComparison && focused) {
            ($("#submission-comparison-load") || $("#submission-comparison-select") ||
              $("#submission-comparison-toggle"))?.focus({ preventScroll: true });
          } else if (type === "events" && compareFocus) {
            (document.getElementById(compareFocus) || $("#submission-comparison-toggle"))?.focus({ preventScroll: true });
          } else if (focused && next.isConnected) {
            const focusTarget = next.querySelector(".load-more") || next;
            if (focusTarget === next) next.tabIndex = -1;
            focusTarget.focus({ preventScroll: true });
          }
        } catch (error) {
          if (current()) {
            if (error.unauthorized) handleError(error);
            else announce(`Unable to load this page. ${error.message}`);
          }
        } finally {
          if (detailPageRequests.get(field) === request) detailPageRequests.delete(field);
          if (current() && detailPageRequests.get(field)?.version !== request.version) {
            document.querySelectorAll(pagingControls).forEach((control) => { control.disabled = false; });
            if (ownsFocus && document.activeElement === document.body)
              $(pagingSource)?.querySelector(".load-more")?.focus({ preventScroll: true });
          }
        }
      },
    },
    label,
  );
}
function managementField(label, control) {
  return h("label", { className: "management-field" }, h("span", {}, label), control);
}
function formValue(form, name) {
  return form.elements.namedItem(name)?.value?.trim() || "";
}
const issueLabelReaders = new WeakMap();
function issueLabelEditor(existing = []) {
  const labels = [...existing];
  const input = h("input", { type: "text", autocomplete: "off" });
  const list = h("ul", { "aria-label": "Issue labels" });
  const field = h("fieldset", { className: "management-field", "data-issue-label-editor": "" },
    h("legend", {}, "Labels"), list, managementField("New label", input),
    h("button", { type: "button", className: "management-secondary", onClick: add }, "Add label"));
  function markChanged() {
    draw();
    input.focus();
    field.dispatchEvent(new Event("input", { bubbles: true }));
  }
  function draw() {
    list.hidden = !labels.length;
    list.replaceChildren(...labels.map((label, index) => h("li", {},
      h("span", {}, label), " ",
      h("button", {
        type: "button", className: "management-secondary", "aria-label": `Remove label ${label}`,
        onClick: () => { labels.splice(index, 1); markChanged(); },
      }, "Remove"))));
  }
  function add() {
    const label = input.value.trim();
    if (!label) { input.focus(); return; }
    labels.push(label);
    input.value = "";
    markChanged();
  }
  input.addEventListener("keydown", (event) => {
    if (event.key !== "Enter" || event.isComposing) return;
    event.preventDefault();
    add();
  });
  issueLabelReaders.set(field, () => {
    const pending = input.value.trim();
    return pending ? [...labels, pending] : [...labels];
  });
  draw();
  return field;
}
function readIssueLabels(form) {
  return issueLabelReaders.get(form.querySelector("[data-issue-label-editor]"))();
}
function priorityOptions(selected) {
  return ["low", "medium", "high", "critical"].map((value) =>
    h("option", { value, selected: value === selected }, value[0].toUpperCase() + value.slice(1)),
  );
}
const issueCriteriaReaders = new WeakMap();
function acceptanceCriteriaEditor(existing = []) {
  const list = h("div", { className: "management-form" });
  const fields = [];
  const add = h("button", { type: "button", className: "management-secondary", onClick: () => appendCriterion() }, "Add criterion");
  const fieldset = h("fieldset", { className: "management-field", "data-issue-criteria-editor": "" },
    h("legend", {}, "Acceptance criteria"), list, add);

  function changed() {
    fields.forEach(({ label, remove }, index) => {
      label.textContent = `Criterion ${index + 1}`;
      remove.setAttribute("aria-label", `Remove criterion ${index + 1}`);
    });
    fieldset.dispatchEvent(new Event("input", { bubbles: true }));
  }

  function appendCriterion(original, interactive = true) {
    const label = h("span", {}, `Criterion ${fields.length + 1}`);
    const input = h("textarea", { rows: 3 });
    input.value = original ?? "";
    const initial = input.value;
    const remove = h("button", {
      type: "button", className: "management-secondary", "aria-label": `Remove criterion ${fields.length + 1}`,
      onClick: () => {
        const index = fields.findIndex(entry => entry.row === row);
        fields.splice(index, 1);
        row.remove();
        changed();
        (fields[index]?.input ?? fields.at(-1)?.input ?? add).focus();
      },
    }, "Remove");
    const row = h("div", { className: "management-field" }, h("label", { className: "management-field" }, label, input), remove);
    fields.push({ row, label, input, remove, original, initial });
    list.append(row);
    if (interactive) {
      changed();
      input.focus();
    }
  }

  if (existing.length) existing.forEach(value => appendCriterion(value, false));
  else appendCriterion(undefined, false);
  issueCriteriaReaders.set(fieldset, () => fields.flatMap(({ input, original, initial }) => {
    if (original !== undefined && input.value === initial) return [original];
    return input.value.trim() ? [input.value] : [];
  }));
  return fieldset;
}

function readAcceptanceCriteria(form) {
  return issueCriteriaReaders.get(form.querySelector("[data-issue-criteria-editor]"))();
}
function issueEditForm(issue) {
  const canEditSprint = snapshot?.project === issue.project;
  const projectSprints = canEditSprint ? snapshot.sprints : [];
  const field = (name, label, value, type = "text", attributes = {}) =>
    managementField(label, h("input", { name, type, value: value ?? "", ...attributes }));
  const textarea = (name, label, value, rows = 3) =>
    managementField(label, h("textarea", { name, rows }, value ?? ""));
  const sprintOptions = [
    h("option", { value: "", selected: !issue.sprint }, "No sprint"),
    // The independently read project overview can lag this issue's revision.
    issue.sprint && !projectSprints.some((sprint) => sprint.id === issue.sprint)
      ? h("option", { value: issue.sprint, selected: true }, `Current sprint (${issue.sprint})`) : null,
    ...projectSprints.filter((sprint) => sprint.state !== "completed" || sprint.id === issue.sprint).map((sprint) =>
      h("option", { value: sprint.id, selected: sprint.id === issue.sprint }, `${sprint.name} · ${sprint.state}`),
    ),
  ];
  return h(
    "details",
    { className: "management-panel" },
    h("summary", {}, "Edit issue"),
    h(
      "form",
      {
        id: "edit-issue-form",
        className: "management-form",
        onSubmit: (event) => {
          event.preventDefault();
          const form = event.currentTarget;
          const estimateText = formValue(form, "estimate");
          const parent = formValue(form, "parent");
          const sprint = formValue(form, "sprint");
          const changes = {};
          const update = (key, value, old) => {
            if (JSON.stringify(value) !== JSON.stringify(old)) changes[key] = value;
          };
          const optional = (key, value) => {
            if (value !== (issue[key] ?? null)) changes[value === null ? `clear_${key}` : key] = value ?? true;
          };
          // A single-line input removes CR/LF before any user interaction. Compare
          // its submitted value to that same projection, not the stored title.
          const displayedTitle = issue.title.replace(/[\r\n]/g, "").trim();
          update("title", formValue(form, "title"), displayedTitle);
          update("description", form.elements.namedItem("description").value, issue.description.replace(/\r\n?/g, "\n"));
          update("acceptance_criteria", readAcceptanceCriteria(form), issue.acceptance_criteria);
          update("priority", formValue(form, "priority"), issue.priority);
          update("labels", readIssueLabels(form), issue.labels);
          optional("estimate", estimateText ? Number(estimateText) : null);
          optional("parent", parent || null);
          if (canEditSprint) optional("sprint", sprint || null);
          if (!Object.keys(changes).length) {
            setManagementStatus(form, "No changes to save.");
            return;
          }
          if ((issue.submission || issue.review) && !["done", "canceled"].includes(issue.state) &&
              !confirm("Save these edits? They will clear the current submission and review. Work in review will return to In progress.")) return;
          submitManagementCommand(form, { op: "issue_update", key: issue.key, expected_revision: issue.revision, ...changes }, "Issue details saved.");
        },
      },
      field("title", "Title", issue.title, "text", { required: true, "aria-label": "Title" }),
      textarea("description", "Description", issue.description, 4),
      managementField("Priority", h("select", { name: "priority", "aria-label": "Priority" }, ...priorityOptions(issue.priority))),
      acceptanceCriteriaEditor(issue.acceptance_criteria),
      issueLabelEditor(issue.labels),
      h(
        "div",
        { className: "management-grid" },
        field("estimate", "Estimate", issue.estimate, "number", { min: 0, step: "any", "aria-label": "Estimate" }),
        canEditSprint ? managementField("Sprint", h("select", { name: "sprint", "aria-label": "Sprint" }, ...sprintOptions)) :
          h("small", {}, `Select project ${issue.project} to edit sprint membership.`),
      ),
      field("parent", "Parent issue key", issue.parent, "text", { placeholder: "Optional issue key", "aria-label": "Parent issue key" }),
      h("p", { className: "management-status", "data-form-status": "", role: "status", "aria-live": "polite" }),
      h("div", { className: "management-actions" }, h("button", { type: "submit", className: "management-primary" }, "Save changes")),
    ),
  );
}
function assignmentAgents(project, current = null) {
  const agents = snapshot?.agents || [];
  if (!boardOperator() || !project.startsWith("private-")) return agents;
  const scoped = currentPrivateProject();
  if (scoped?.key !== project) return [];
  return agents.filter((agent) => agent.id === scoped.owner || agent.id === current || snapshot.project_members.includes(agent.id));
}
function issueAssignmentForm(issue) {
  if (boardOperator() && issue.project.startsWith("private-") && currentPrivateProject()?.key !== issue.project)
    return h("p", { className: "management-hint" }, "Select this issue's project to edit its assignment.");
  if (boardOperator() && issue.lease) return h("p", { className: "management-hint" },
    "Assignment is locked while a worker lease exists. Worker release and expired-claim recovery stay outside this browser session.");
  const inactive = inactiveAssignee(issue);
  const options = [
    h("option", { value: "", selected: !issue.assignee }, "Unassigned"),
    ...assignmentAgents(issue.project, issue.assignee).filter((agent) => agent.active || agent.id === issue.assignee).map((agent) =>
      h("option", { value: agent.id, selected: agent.id === issue.assignee }, `${agent.name} (@${agent.id})${agent.active ? "" : " · inactive"}`),
    ),
  ];
  return h(
    "form",
    {
      className: "management-form management-panel",
      onSubmit: (event) => {
        event.preventDefault();
        const form = event.currentTarget;
        const assignee = formValue(form, "assignee") || null;
        const unchangedAssignee = assignee === issue.assignee;
        if (unchangedAssignee && inactiveAssignee(issue)) {
          setManagementStatus(form, inactiveAssignmentHint);
          return;
        }
        const requeue = unchangedAssignee && Boolean(issue.lease || issue.state === "in_review");
        if (unchangedAssignee && !requeue) {
          setManagementStatus(form, "Choose a different assignee to change the assignment.");
          return;
        }
        if (requeue) {
          const consequence = issue.lease
            ? "This revokes the current claim."
            : "This clears the current submission and review. Previous records remain in issue history.";
          if (!confirm(`Return ${issue.key} to Ready without changing its assignee? ${consequence}`)) return;
        } else if ((issue.lease || (issue.submission && !["done", "canceled"].includes(issue.state))) &&
            !confirm("Change the assignment? This can revoke a claim or clear review evidence.")) return;
        submitManagementCommand(
          form,
          { op: "issue_assign", key: issue.key, expected_revision: issue.revision, assignee },
          requeue ? "Issue returned to Ready; assignee unchanged." : "Assignment saved.",
        );
      },
    },
    h("h4", {}, "Assignment"),
    managementField("Assignee", h("select", { name: "assignee", "aria-label": "Assignee" }, ...options)),
    inactive ? h("p", { className: "management-hint" }, inactiveAssignmentHint) : issue.lease || issue.state === "in_review"
      ? h("p", { className: "management-hint" }, "Keep the same assignee to return this issue to Ready after confirmation.")
      : null,
    h("p", { className: "management-status", "data-form-status": "", role: "status", "aria-live": "polite" }),
    h("div", { className: "management-actions" }, h("button", { type: "submit", className: "management-secondary" }, "Save assignment")),
  );
}
function issueTransitionForm(issue) {
  const inactive = inactiveAssignee(issue);
  if (issue.lease) return h("p", { className: "muted prose" }, inactive ? inactiveAssignmentHint
    : "The worker controls status while a lease exists. No lease credentials are available in this workspace.");
  const canClose = issue.state === "in_review" && issue.review?.approved && issue.review.submission_id === issue.submission?.id;
  const choices = (issueTransitions[issue.state] || []).filter((state) =>
    state !== "in_review" && (state !== "done" || (canClose && !inactive)) && (state !== "in_progress" || !inactive));
  if (!choices.length) return h("p", { className: "muted prose" }, "No state transitions are available.");
  return h(
    "form",
    {
      className: "management-form management-panel",
      onSubmit: (event) => {
        event.preventDefault();
        const form = event.currentTarget;
        // Keyboard submission still fires on the focusable, aria-disabled
        // action while an unrelated draft delays readback.
        if (form.querySelector('button[aria-disabled="true"]')) return;
        const state = event.submitter?.value || formValue(form, "state");
        if (inactiveAssignee(issue) && ["in_progress", "done"].includes(state)) {
          setManagementStatus(form, inactiveAssignmentHint);
          return;
        }
        submitManagementCommand(
          form,
          { op: "issue_transition", key: issue.key, expected_revision: issue.revision, state },
          "Issue status updated.",
        );
      },
    },
    h("h4", {}, "Status"),
    canClose && !inactive ? h("p", { className: "management-hint" }, "Independent review approved this submission. Mark it done to close the issue.") : null,
    canClose && !inactive ? h("div", { className: "management-actions" },
      h("button", { type: "submit", value: "done", className: "management-primary" }, "Mark done")) : null,
    managementField(
      "Move to",
      h("select", { name: "state", "aria-label": "Move to" }, ...choices.map((state) => h("option", { value: state }, stateNames[state]))),
    ),
    h("p", { className: "management-status", "data-form-status": "", role: "status", "aria-live": "polite" }),
    h("div", { className: "management-actions" }, h("button", { type: "submit", className: "management-secondary" }, "Update status")),
  );
}
function issueReviewForm(issue) {
  if (!canManageProjects() || issue.state !== "in_review" || !issue.submission || issue.review) return null;
  if (detailSubmission && detailSubmission !== issue.submission.id) return null;
  if (matchesWorker(issue)) {
    return h("p", { className: "management-readonly" }, "This submission needs a reviewer other than its worker.");
  }
  return h(
    "form",
    {
      "data-review-submission": issue.submission.id,
      className: "management-form management-panel",
      onSubmit: (event) => {
        event.preventDefault();
        const form = event.currentTarget;
        if (form.querySelector('button[aria-disabled="true"]')) return;
        const approved = event.submitter?.value === "approve";
        submitManagementCommand(
          form,
          {
            op: "issue_review",
            key: issue.key,
            expected_revision: issue.revision,
            submission_id: issue.submission.id,
            approved,
            note: form.elements.namedItem("review-note").value,
          },
          approved ? "Review approved." : "Changes requested.",
        );
      },
    },
    h("h4", {}, "Review submission"),
    managementField("Review note", h("textarea", { name: "review-note", required: true, rows: 3, "aria-label": "Review note" })),
    h("p", { className: "muted prose" }, "Workboard checks reviewer permissions and submission revision on the server."),
    h("p", { className: "management-status", "data-form-status": "", role: "status", "aria-live": "polite" }),
    h(
      "div",
      { className: "management-review-actions" },
      h("button", { type: "submit", value: "approve", className: "management-primary" }, "Approve"),
      h("button", { type: "submit", value: "request_changes", className: "management-secondary" }, "Request changes"),
    ),
  );
}
function issueSubmissionForm(issue) {
  if (!writerAgent || issue.state !== "in_progress" || issue.assignee !== writerAgent.id || issue.lease) return null;
  const evidenceFields = () => h("div", { className: "management-grid", "data-evidence": "" },
    managementField("Evidence reference", h("input", { name: "reference", required: true })),
    managementField("Evidence summary", h("input", { name: "evidence_summary", required: true })));
  const evidence = h("div", { className: "management-form" }, evidenceFields());
  return h("form", {
    className: "management-form management-panel",
    onSubmit: (event) => {
      event.preventDefault();
      const form = event.currentTarget;
      submitManagementCommand(form, {
        op: "issue_submit", key: issue.key, expected_revision: issue.revision,
        summary: formValue(form, "summary"),
        evidence: Array.from(evidence.children, (row) => ({
          reference: row.querySelector('[name="reference"]').value.trim(),
          summary: row.querySelector('[name="evidence_summary"]').value.trim(),
        })),
      }, "Evidence submitted for independent review.");
    },
  }, h("h4", {}, "Submit work"),
    managementField("Submission summary", h("textarea", { name: "summary", required: true, rows: 3 })),
    evidence,
    h("button", { type: "button", "data-disable-while-submitting": "", className: "management-secondary", onClick: (event) => {
      if (evidence.children.length >= 64) return;
      const row = evidenceFields();
      row.append(h("button", { type: "button", "data-disable-while-submitting": "", className: "text-button", onClick: () => {
        row.remove();
        addEvidence.disabled = false;
        addEvidence.focus();
      } }, "Remove this reference"));
      evidence.append(row);
      const addEvidence = event.currentTarget;
      addEvidence.disabled = evidence.children.length === 64;
      row.querySelector("input").focus();
    } }, "Add evidence reference"),
    h("p", { className: "management-status", "data-form-status": "", role: "status" }),
    h("button", { type: "submit", className: "management-primary" }, "Submit for review"));
}
function issueRelationships(issue) {
  const kinds = { blocks: "Blocks", blocked_by: "Is blocked by", relates_to: "Relates to", duplicates: "Duplicates" };
  const add = h("form", {
    className: "management-form management-panel",
    onSubmit: (event) => {
      event.preventDefault();
      const form = event.currentTarget;
      const other = formValue(form, "other");
      const choice = formValue(form, "relationship");
      const incoming = choice === "blocked_by";
      submitManagementCommand(form, {
        op: "link_add", kind: incoming ? "blocks" : choice,
        source: incoming ? other : issue.key, target: incoming ? issue.key : other,
      }, "Relationship added.");
    },
  }, h("h4", {}, "Add a relationship"),
    managementField("Other issue key", h("input", { name: "other", required: true, placeholder: "e.g. AG-12" })),
    managementField("Relationship", h("select", { name: "relationship", "aria-label": "Relationship" },
      Object.entries(kinds).map(([value, label]) => h("option", { value }, label)))),
    h("p", { className: "management-status", "data-form-status": "", role: "status" }),
    h("button", { type: "submit", className: "management-secondary" }, "Add relationship"));
  return h("div", { className: "management-form" }, add, detail.links.map((link) => {
    const other = link.source === issue.key ? link.target : link.source;
    const incoming = link.source !== issue.key;
    const label = incoming && link.kind === "duplicates" ? "Duplicated by" :
      kinds[incoming && link.kind === "blocks" ? "blocked_by" : link.kind];
    return h("form", {
      className: "management-panel",
      onSubmit: (event) => {
        event.preventDefault();
        if (!confirm(`Remove the ${label.toLowerCase()} relationship with ${other}?`)) return;
        submitManagementCommand(event.currentTarget, { op: "link_remove", ...link }, "Relationship removed.");
      },
    }, h("p", { className: "prose" }, `${label} ${other}`),
      h("button", { type: "submit", className: "management-secondary", "aria-label": `Remove relationship with ${other}` }, "Remove"),
      h("p", { className: "management-status", "data-form-status": "", role: "status" }));
  }));
}
function issueManagementContent(issue) {
  if (!canManageProjects())
    return h("p", { className: "management-readonly" }, "Read-only access. Sign in as a Board Operator or connect with an active agent key to manage this issue.");
  return h(
    "div",
    { className: "issue-management" },
    h("p", { className: "management-status", role: "status", "aria-live": "polite" }, issueActionNotice),
    issueTransitionForm(issue),
    issueAssignmentForm(issue),
    issue.lease ? null : issueEditForm(issue),
    issueSubmissionForm(issue),
    issueRelationships(issue),
  );
}
function clearIssueCreateNotice() {
  pendingCreatedCard = null;
  const notice = $("#issue-create-notice");
  notice.replaceChildren();
  notice.hidden = true;
}
function showOutsideSprintNotice(key) {
  const notice = $("#issue-create-notice");
  notice.replaceChildren(
    document.createTextNode(`${key} was created outside your current sprint filter. `),
    h("button", { type: "button", className: "text-button", onClick: () => {
      clearFilters();
      $("#search").value = key;
      clearIssueCreateNotice();
      pendingCreatedCard = key;
      render();
      if (pendingCreatedCard) $("#search").focus(); // Keep focus until readback brings in the card.
    } }, "Show on board"),
  );
  notice.hidden = view !== "board";
}
const unavailableCreateSprint = "Your selected sprint is no longer available. Choose another sprint or No sprint.";
function syncCreateSprintValidity() {
  const sprint = $("#create-issue-form").elements.namedItem("sprint");
  const unavailable = Boolean(sprint.selectedOptions[0]?.disabled);
  sprint.setCustomValidity(unavailable ? unavailableCreateSprint : "");
  const notice = $("#create-sprint-notice");
  const message = unavailable ? unavailableCreateSprint : "";
  if (notice.textContent !== message) notice.textContent = message;
  notice.hidden = !unavailable;
}
function syncCreateSprintOptions(initial = false) {
  const form = $("#create-issue-form");
  if (!snapshot || formValue(form, "project") !== snapshot.project) return;
  const sprint = form.elements.namedItem("sprint");
  const eligible = snapshot.sprints.filter((item) => item.state === "planned" || item.state === "active");
  const usable = (id) => eligible.some((item) => item.id === id);
  const filter = $("#sprint").value;
  const selection = initial ? (usable(filter) ? filter : "") : sprint.value;
  const unavailable = selection && !usable(selection);
  const existingName = sprint.selectedOptions[0]?.dataset.sprintName;
  const choices = [
    { value: "", label: "No sprint" },
    ...eligible.map((item) => ({ value: item.id, label: `${item.name} · ${item.state}`, name: item.name })),
  ];
  if (unavailable) {
    const name = snapshot.sprints.find((item) => item.id === selection)?.name || existingName || selection;
    choices.push({ value: selection, label: `${name} · unavailable`, name, disabled: true });
  }
  if (sprint.options.length !== choices.length || choices.some((choice, index) => {
    const option = sprint.options[index];
    return option.value !== choice.value || option.textContent !== choice.label ||
      option.disabled !== Boolean(choice.disabled);
  })) {
    sprint.replaceChildren(...choices.map(({ value, label, name, disabled }) =>
      h("option", { value, disabled: Boolean(disabled), ...(name ? { "data-sprint-name": name } : {}) }, label),
    ));
  }
  sprint.value = selection;
  syncCreateSprintValidity();
}
function populateCreateIssueOptions() {
  const form = $("#create-issue-form");
  const current = snapshot.projects.find((item) => item.key === selectedProject);
  const project = form.elements.namedItem("project");
  project.value = current.key;
  $("#create-issue-project-context").textContent = `Project: ${current.key} · ${current.name}`;
  const assignee = form.elements.namedItem("assignee");
  assignee.replaceChildren(
    h("option", { value: "", selected: true }, "Unassigned"),
    ...assignmentAgents(current.key).filter((agent) => agent.active).map((agent) => h("option", { value: agent.id }, `${agent.name} (@${agent.id})`)),
  );
  syncCreateSprintOptions(true);
}
function openCreateIssue(event) {
  if (!canCreateIssue()) return;
  createIssueOpener = { id: event.currentTarget.id, project: selectedProject, auth: authVersion };
  const form = $("#create-issue-form");
  form.reset();
  $("#create-issue-details").open = false;
  $("#create-issue-criteria").replaceChildren(acceptanceCriteriaEditor());
  delete form.dataset.dirty;
  populateCreateIssueOptions();
  $("#create-issue-labels").replaceChildren(issueLabelEditor());
  clearIssueCreateNotice();
  setManagementStatus(form, "");
  $("#create-issue-dialog").showModal();
  form.elements.namedItem("title").focus();
}
function createIssueFormSubmit(event) {
  event.preventDefault();
  const form = event.currentTarget;
  const sprint = form.elements.namedItem("sprint");
  if (!sprint.reportValidity()) return;
  const estimateText = formValue(form, "estimate");
  const command = {
    op: "issue_create",
    project: formValue(form, "project"),
    kind: formValue(form, "kind"),
    title: formValue(form, "title"),
    description: form.elements.namedItem("description").value,
    acceptance_criteria: readAcceptanceCriteria(form),
    assignee: formValue(form, "assignee") || null,
    parent: formValue(form, "parent") || null,
    sprint: formValue(form, "sprint") || null,
    labels: readIssueLabels(form),
    estimate: estimateText ? Number(estimateText) : null,
    priority: formValue(form, "priority"),
  };
  submitManagementCommand(form, command, "Issue created.", null, (result) => {
    const filter = $("#sprint").value;
    if (filter && command.sprint !== filter && result.key) showOutsideSprintNotice(result.key);
  });
}
function renderDetail(readback = {}) {
  if (!detail) return;
  const i = detail.issue;
  if (earlierSubmissionView()) {
    $("#detail-key").textContent = `${i.project} / ${i.key}`;
    showIssueDetail([
      h("h2", { id: "detail-title" }, i.title),
      earlierSubmissionSection(i),
      issueHistory(),
    ], readback);
    return;
  }
  const handoff = issueHandoff(i, detail.blockers.length > 0, Date.now() + serverOffset);
  $("#detail-key").textContent = `${i.project} / ${i.key}`;
  const evidence = i.submission ? detailSection("Submitted evidence", h("div", {},
    submissionComparison(i), submissionRecord(i.submission), issueReviewForm(i))) : null;
  if (evidence && detailSubmission === i.submission.id) {
    evidence.id = "linked-submission";
    evidence.dataset.currentSubmission = detailSubmission;
  }
  const review = i.review && i.review.submission_id === i.submission?.id
    ? detailSection("Independent review", recordedReview(i.review)) : null;
  if (review) {
    review.dataset.reviewDecision = i.review.submission_id;
    if (i.state === "done") review.querySelector("h3").setAttribute("aria-describedby", "detail-state");
  }
  const nodes = [
    h(
      "div",
      { className: "detail-badges" },
      kindBadge(i.kind),
      h("span", { id: "detail-state", "aria-label": `Current issue status: ${stateNames[i.state]}` }, stateBadge(i.state)),
      priority(i.priority),
    ),
    h("h2", { id: "detail-title" }, i.title),
    ...(evidence?.id ? [evidence, review].filter(Boolean) : []),
    handoffFields(handoff, {
      id: "detail-handoff", className: "detail-properties handoff-properties",
    }),
    h("p", { id: "detail-handoff-note", className: "muted prose", role: "status", hidden: !handoff.hint }, handoff.hint),
    h(
      "dl",
      { className: "detail-properties" },
      property("Parent", i.parent ? issueLink(i.parent) : "None"),
      property(
        "Sprint",
        snapshot?.sprints.find((s) => s.id === i.sprint)?.name ||
          i.sprint ||
          "None",
      ),
      property("Estimate", i.estimate ?? "Not estimated"),
      property("Revision", String(i.revision)),
      property("Updated", absoluteTime(i.updated_at)),
    ),
  ];
  if (i.lease) nodes.push(leaseNode(i.lease));
  if (i.labels.length)
    nodes.push(
      h(
        "div",
        { className: "card-labels" },
        i.labels.map((l) => h("span", { className: "tag" }, l)),
      ),
    );
  nodes.push(
    detailSection(
      "Description",
      h(
        "div",
        { className: "prose" },
        i.description || "No description provided.",
      ),
    ),
  );
  if (i.acceptance_criteria.length)
    nodes.push(
      detailSection(
        "Acceptance criteria",
        h(
          "ul",
          { className: "criteria" },
          i.acceptance_criteria.map((c) => h("li", {}, c)),
        ),
      ),
    );
  if (detail.blockers.length)
    nodes.push(
      detailSection(
        "Unresolved blockers",
        h(
          "div",
          {},
          detail.blockers.map((key) =>
            h(
              "div",
              { className: "relation" },
              h("span", {}, "Blocked by"),
              issueLink(key, null, { onClick: () => openIssueRelation(key) }),
            ),
          ),
        ),
      ),
    );
  if (detail.children.length) nodes.push(childIssuesSection(i, detail.children));
  if (detail.links.length)
    nodes.push(
      detailSection(
        "Linked issues",
        h(
          "div",
          {},
          detail.links.map((link) => {
            const outgoing = link.source === i.key;
            const label =
              link.kind === "blocks"
                ? outgoing
                  ? "Blocks"
                  : "Blocked by"
                : link.kind === "relates_to"
                  ? "Related to"
                  : outgoing
                    ? "Duplicates"
                    : "Duplicated by";
            return h(
              "div",
              { className: "relation" },
              h("span", {}, label),
              issueLink(outgoing ? link.target : link.source, null, {
                onClick: () => openIssueRelation(outgoing ? link.target : link.source),
              }),
            );
          }),
        ),
      ),
    );
  if (Object.keys(i.metadata).length)
    nodes.push(
      detailSection(
        "Agent context",
        h(
          "pre",
          { className: "metadata" },
          JSON.stringify(i.metadata, null, 2),
        ),
      ),
    );
  if (evidence && !evidence.id) nodes.push(...[evidence, review].filter(Boolean));
  nodes.push(detailSection("Comments & handoffs", commentsContent()));
  nodes.push(detailSection("Management", issueManagementContent(i)));
  nodes.push(detailSection("Issue history", issueHistory()));
  showIssueDetail(nodes, readback);
}
function showIssueDetail(nodes, { reloadFocus, previousSubmission, preserveReading }) {
  const scroll = $("#issue-dialog").scrollTop;
  const active = document.activeElement;
  const acceptedForm = active?.closest("form[data-accepted-revision]") || $("#detail-content form[data-accepted-revision]");
  const readback = acceptedForm && detail.issue.revision >= Number(acceptedForm.dataset.acceptedRevision);
  const retiredAction = reloadFocus || (readback && (acceptedForm.contains(active) || active === document.body));
  const reviewSubmission = reloadFocus ? previousSubmission :
    acceptedForm?.dataset.reviewSubmission || (detail.issue.state === "done" ? detail.issue.submission?.id : null);
  const reviewDecision = reviewSubmission ? nodes.find((node) => node.dataset.reviewDecision === reviewSubmission) : null;
  // Only move focus when the read retires the active control. Keep a move
  // the operator made while waiting, including a move into the comparison.
  let resultFocus = null;
  if (retiredAction) {
    const archive = earlierSubmissionView() ? nodes.find((node) => node.id === "linked-submission") : null;
    resultFocus = (reviewDecision || archive)?.querySelector("h3") ||
      nodes.map((node) => node.querySelector("#detail-state")).find(Boolean) || nodes.find((node) => node.id === "detail-title");
  }
  const readingSection = (readback || preserveReading) && !resultFocus && active?.matches("a[href], summary")
    ? active.closest(".detail-section") : null;
  const resumedReading = readingSection && nodes.find((node) => node.matches(".detail-section") &&
    node.querySelector("h3")?.textContent === readingSection.querySelector("h3")?.textContent);
  const readingFocus = resumedReading && [...resumedReading.querySelectorAll("a[href], summary")].find((node) =>
    node.tagName === active.tagName && node.textContent === active.textContent &&
    node.getAttribute("href") === active.getAttribute("href"));
  // A refresh may retire the exact submission currently open in this
  // deep link, without any local write or manual reload.
  const archivedReadingFocus = !resultFocus && earlierSubmissionView() &&
    active?.matches("a[href], summary") && active.closest("#linked-submission[data-current-submission]")?.dataset.currentSubmission === detailSubmission
    ? nodes.find((node) => node.id === "linked-submission")?.querySelector("h3") : null;
  const childReadingFocus = !focusSubmission && childIssueReadingFocus(active, nodes);
  const compareFocus = comparisonFocusId();
  const paging = document.activeElement?.matches(".load-more")
    ? document.activeElement.closest("#issue-events, #issue-comments")?.id : null;
  $("#detail-content").replaceChildren(...nodes);
  $("#issue-dialog").scrollTop = scroll;
  if (focusSubmission) {
    const heading = $("#linked-submission h3");
    if (heading) {
      heading.tabIndex = -1;
      heading.focus();
    }
    focusSubmission = false;
  }
  if (paging) {
    const list = document.getElementById(paging);
    if (list) {
      const focusTarget = list.querySelector(".load-more:not(:disabled)") || list;
      if (focusTarget === list) list.tabIndex = -1;
      focusTarget.focus({ preventScroll: true });
    }
  }
  if (compareFocus) {
    const target = document.getElementById(compareFocus) || $("#submission-comparison-toggle") || $("#linked-submission h3");
    if (target?.matches("h3")) target.tabIndex = -1;
    target?.focus({ preventScroll: true });
  } else if (resultFocus) {
    resultFocus.tabIndex = -1;
    resultFocus.focus();
  } else if (childReadingFocus) {
    if (childReadingFocus.matches("h2, h3")) childReadingFocus.tabIndex = -1;
    childReadingFocus.focus({ preventScroll: true });
  } else if (readingFocus) {
    readingFocus.focus({ preventScroll: true });
  } else if (archivedReadingFocus) {
    archivedReadingFocus.tabIndex = -1;
    archivedReadingFocus.focus();
  }
  updateLeases();
}
function focusedDetailEditor() {
  const active = document.activeElement;
  if (!active || !$("#detail-content").contains(active)) return false;
  const editor = active.closest("form, .management-panel > summary");
  return Boolean(editor && editor.dataset.saving !== "readback" && !editor.hasAttribute("data-accepted-revision"));
}
function discardUnavailableDetail() {
  detailVersion++;
  detailKey = detailSubmission = detail = null;
  detailSignature = issueActionNotice = "";
  detailHistoryEntry = null;
  detailReload = null;
  focusSubmission = false;
  $("#detail-content").replaceChildren();
  $("#detail-key").textContent = "";
  $("#detail-stale").hidden = true;
  const dialog = $("#issue-dialog");
  if (dialog.open) dialog.close();
}
async function refreshDetail({ discardEdits = false } = {}) {
  const requested = detailKey;
  const version = detailVersion;
  const draft = detailDraft;
  if (!requested || detailReload?.version === version) return;
  const reload = discardEdits ? { version, focus: document.activeElement } : null;
  if (reload) detailReload = reload;
  const read = ++detailRead;
  const sameIssueView = () => version === detailVersion && requested === detailKey;
  const current = () => read === detailRead && sameIssueView();
  try {
    const data = await api(`/api/issues/${encodeURIComponent(requested)}`);
    if (!current()) return;
    const next = JSON.stringify([data, Boolean(inactiveAssignee(data.issue))]);
    const movedIntoEditor = reload && document.activeElement !== reload.focus && focusedDetailEditor();
    const discard = reload && draft === detailDraft && !movedIntoEditor;
    if (!discard && detailSignature === next) return;
    const awaitingAcceptedRevision = [...$("#detail-content").querySelectorAll("form[data-accepted-revision]")]
      .some((form) => data.issue.revision < Number(form.dataset.acceptedRevision));
    if (awaitingAcceptedRevision || $("#detail-content form[data-saving='true']") ||
        (!discard && ($("#detail-content form[data-dirty]") || focusedDetailEditor()))) {
      $("#detail-stale").hidden = false;
      return;
    }
    const reloadFocus = discard && document.activeElement === $("#reload-issue");
    const previousSubmission = detail?.issue.review ? null : detail?.issue.submission?.id;
    $("#detail-stale").hidden = true;
    detailSignature = next;
    if (detail) {
      for (const key of ["activity", "comments"]) {
        const previous = detail[key];
        const incoming = data[key];
        incoming.gaps = [...(previous.gaps ?? [])];
        const newestSeen = previous.items[0]?.id;
        const oldestIncoming = incoming.items.at(-1)?.id;
        // IDs are global, not consecutive for one issue. A disjoint window
        // can contain missing rows even when the nearest IDs appear close.
        if (incoming.next_before && newestSeen != null && oldestIncoming > newestSeen) {
          incoming.gaps.unshift({ before: incoming.next_before, through: newestSeen });
        }
        if (
          previous.items.length > 100 ||
          previous.next_before !== incoming.next_before ||
          incoming.gaps.length
        ) {
          const merged = new Map(
            [...detail[key].items, ...data[key].items].map((item) => [
              item.id,
              item,
            ]),
          );
          data[key].items = [...merged.values()].sort((a, b) => b.id - a.id);
          data[key].next_before = detail[key].next_before;
        }
      }
    }
    detail = data;
    renderDetail({ reloadFocus, previousSubmission, preserveReading: Boolean(reload) });
  } catch (error) {
    // A newer request doesn't cancel a denial for the same open issue.
    if (error.status === 404 && sameIssueView() && detail) {
      discardUnavailableDetail();
      updateUrl();
      handleError(new Error("This issue is unavailable."));
      return;
    }
    if (!current()) return;
    if (error.unauthorized) authPrompt(error.message);
    else if (!detail)
      $("#detail-content").replaceChildren(
        h("h2", { id: "detail-title" }, "Unable to load this issue"),
        h("p", { className: "prose" }, error.message),
      );
    else handleError(error);
  } finally {
    if (detailReload === reload) detailReload = null;
  }
}
function canDismissDraft(dialog, message) {
  if (dialog.querySelector("form[data-saving='true']")) return false;
  return !dialog.querySelector("form[data-dirty]") || confirm(message);
}
function openLinkedIssue(linked) {
  if (linked.attention && !snapshot.issues.some((issue) => issue.key === linked.key)) {
    const notice = $("#error");
    notice.textContent = "This issue is unavailable in the selected project.";
    notice.hidden = false;
    updateUrl();
    return;
  }
  openIssue(linked.key, { submission: linked.submission });
}
function dismissDetailForNavigation(dialog) {
  detailClosedByHistory = true;
  detailKey = detailSubmission = detail = null;
  detailVersion++;
  dialog.close();
}
function openIssueRelation(key) {
  const project = /^([A-Z]{1,16})-[1-9][0-9]*$/.exec(key)?.[1];
  if (view !== "attention" || !project || project === selectedProject) {
    openIssue(key);
    return;
  }
  const dialog = $("#issue-dialog");
  if (!canDismissDraft(dialog, "Discard unsaved edits and open the linked issue?")) return;
  history.pushState({ attentionIssue: true }, "", workspaceUrl(key, null, project, ""));
  attentionFilters = attentionFiltersFrom();
  dismissDetailForNavigation(dialog);
  pendingDetail = { key, submission: null, project, attention: true };
  switchProject(project, { fromHistory: true });
}
function openIssue(key, { fromBoardCard = false, submission = null, push = false, fromHistoryRecord = false } = {}) {
  const dialog = $("#issue-dialog");
  if (dialog.open && !canDismissDraft(dialog, "Discard unsaved edits and open the linked issue?")) return;
  $("#detail-stale").hidden = true;
  $("#reload-issue").disabled = false;
  detailKey = key;
  detailSubmission = submission;
  detailHistoryEntry = push ? (fromHistoryRecord ? { submissionRoute: true } : { attentionIssue: true }) : history.state;
  focusSubmission = Boolean(submission);
  issueActionNotice = "";
  detail = null;
  detailSignature = "";
  detailVersion++;
  $("#detail-key").textContent = key;
  $("#detail-content").replaceChildren(
    h("h2", { id: "detail-title" }, "Loading issue…"),
  );
  $("#issue-dialog").scrollTop = 0;
  if (!dialog.open) {
    detailOpener = fromBoardCard || push || history.state?.attentionIssue
      ? { key, project: selectedProject, auth: authVersion, view } : null;
    dialog.showModal();
  }
  updateUrl({ push, detailEntry: detailHistoryEntry });
  refreshDetail();
}
function clearFilters({ writeUrl = true } = {}) {
  ["search", "assignee", "kind"].forEach((id) => {
    $(`#${id}`).value = "";
  });
  setSprintFilter("", { writeUrl });
  $("#open-only").checked = false;
}
$("#auth-form").addEventListener("submit", async (event) => {
  event.preventDefault();
  if ($("#connect").disabled) return;
  const key = $("#api-key").value.trim();
  const version = authVersion;
  $("#connect").disabled = true;
  try {
    let initial = null;
    if (key.startsWith("wba_")) {
      $("#api-key").value = "";
      $("#auth-error").hidden = true;
      sessionStorage.removeItem("workboard-key");
      const active = { key, controller: new AbortController(), before: null, ready: false, loaded: false, busy: false };
      adminSession = active;
      initial = await api(overviewPath(), "", active);
      if (version !== authVersion || adminSession !== active) return;
      active.ready = true;
      $("#observer-mode").textContent = "Activity administrator";
    } else {
      const session = await api("/api/session", key, null);
      if (version !== authVersion) return;
      token = key;
      applyIdentity(session, version);
      if (session.role === "board_viewer") sessionStorage.removeItem("workboard-key");
      else sessionStorage.setItem("workboard-key", key);
    }
    $("#api-key").value = "";
    $("#auth-error").hidden = true;
    $("#auth-dialog").close();
    signature = "";
    await refresh(initial);
  } catch (error) {
    if (version === authVersion) authPrompt(error.message);
  } finally {
    $("#connect").disabled = false;
  }
});
$("#auth-dialog").addEventListener("cancel", (event) => event.preventDefault());
$("#create-issue").addEventListener("click", openCreateIssue);
$("#create-issue-form").addEventListener("submit", createIssueFormSubmit);
$("#create-issue-form select[name=sprint]").addEventListener("change", syncCreateSprintValidity);
function showCreatedProject(form, key) {
  form.reset();
  selectProjectWithSprintDraft(key);
  signature = "";
  syncManagementAccess();
  renderProjectLoading();
  clearFilters();
  activityExtra = [];
  activityCursor = null;
  activityLoaded = false;
  activityPageRequest = null;
}
$("#create-private-project-form").addEventListener("submit", (event) => {
  event.preventDefault();
  const form = event.currentTarget;
  if (!boardOperator() || !snapshot?.private_creation_enabled || view !== "planning") return;
  submitManagementCommand(form, { op: "project_create_private_for", name: formValue(form, "name"),
    description: formValue(form, "description"), owner: formValue(form, "owner") },
  "Private project created.", null, (project) => showCreatedProject(form, project.key));
});
$("#private-project-members-form").addEventListener("submit", (event) => {
  event.preventDefault();
  const form = event.currentTarget;
  const scope = currentPrivateProject();
  if (!scope || form.dataset.project !== scope.key || view !== "planning") return;
  const agent = formValue(form, "agent");
  const action = event.submitter?.value;
  if (!agent || !["grant", "revoke"].includes(action)) return;
  const grant = action === "grant";
  if (!confirm(`${grant ? "Grant" : "Revoke"} access for ${agent} ${grant ? "to" : "from"} ${scope.name}?`)) return;
  submitManagementCommand(form, { op: grant ? "project_member_grant" : "project_member_revoke", project: scope.key, agent },
    grant ? "Project access granted." : "Project access revoked.", null);
});
$("#register-agent-form").addEventListener("submit", (event) => {
  event.preventDefault();
  const form = event.currentTarget;
  const id = form.elements.namedItem("id").value;
  const name = formValue(form, "name");
  const capabilities = formValue(form, "capabilities").split(/\r?\n/).map((line) => line.trim()).filter(Boolean);
  submitAgentRosterCommand({ op: "agent_register", id, name, capabilities }, `Registered @${id}.`);
});
$("#create-project-form").addEventListener("submit", (event) => {
  event.preventDefault();
  const form = event.currentTarget;
  const key = formValue(form, "key");
  submitManagementCommand(form,
    { op: "project_create", key, name: formValue(form, "name"), description: formValue(form, "description") },
    `Project ${key} created.`, null, () => showCreatedProject(form, key));
});
$("#create-sprint-form").addEventListener("submit", (event) => {
  event.preventDefault();
  const form = event.currentTarget;
  if (!selectedProject || snapshot?.project !== selectedProject) return;
  submitManagementCommand(form,
    { op: "sprint_create", project: selectedProject, name: formValue(form, "name"), goal: formValue(form, "goal") },
    "Sprint planned.", null, () => form.reset());
});
const createIssueDialog = $("#create-issue-dialog");
const canCloseCreateIssue = () =>
  canDismissDraft(createIssueDialog, "Discard this unsaved issue?");
$("#create-issue-form").addEventListener("input", (event) => {
  event.currentTarget.dataset.dirty = "true";
});
// Reveal an invalid optional field before the browser tries to focus it.
$("#create-issue-details").addEventListener("invalid", (event) => {
  event.currentTarget.open = true;
}, true);
for (const id of ["close-create-issue", "cancel-create-issue"]) {
  $("#" + id).addEventListener("click", () => {
    if (canCloseCreateIssue()) createIssueDialog.close();
  });
}
createIssueDialog.addEventListener("cancel", (event) => {
  if (!canCloseCreateIssue()) event.preventDefault();
});
createIssueDialog.addEventListener("close", () => {
  if (createIssueDialog.open) return;
  const opener = createIssueOpener;
  createIssueOpener = null;
  const focused = document.activeElement;
  if (!opener || opener.project !== selectedProject || opener.auth !== authVersion ||
      view !== "board" || (focused && focused !== document.body && !createIssueDialog.contains(focused))) return;

  // Native focus restoration handles unchanged openers. A live update may
  // replace the empty-board button or switch creation to the board toolbar.
  const action = [document.getElementById(opener.id), $("#create-first-issue"), $("#create-issue")]
    .find((button) => button?.getClientRects().length && !button.disabled);
  (action || $("#search"))?.focus({ preventScroll: true });
});
$("#admin-older").addEventListener("click", () => loadAdminActivity(adminSession, true));
window.addEventListener("pagehide", () => { if (adminSession) authPrompt(); });
$("#sign-out").addEventListener("click", async (event) => {
  if (managerSession) {
    const version = authVersion;
    try {
      const response = await fetch("/login/manager/logout", {
        method: "POST", cache: "no-store", credentials: "omit", redirect: "error",
        headers: { Authorization: `Bearer ${managerSession}` },
      });
      if (!response.ok) throw new Error("logout rejected");
    } catch {
      if (version === authVersion) authPrompt("This tab signed out, but the managed viewer session could not be revoked. Close the browser until it expires.");
      return;
    }
    if (version === authVersion) authPrompt();
    return;
  }
  if (!humanBoardSession) return authPrompt();
  const button = event.currentTarget;
  if (button.disabled) return;
  const viewer = humanBoardSession;
  button.disabled = true;
  try {
    const response = await fetch("/api/human/logout", {
      method: "POST", cache: "no-store", credentials: "same-origin", redirect: "error", signal: AbortSignal.timeout(15000),
      headers: { "X-Workboard-Session-Binding": viewer.binding },
    });
    if (viewer !== humanBoardSession) return;
    if (response.status === 401 || response.status === 403) return authPrompt("Your local account session is no longer valid.");
    if (!response.ok) throw new Error();
    authPrompt();
    location.replace("/human");
  } catch {
    if (viewer !== humanBoardSession) return;
    $("#error").textContent = "Sign-out could not be confirmed. Try again.";
    $("#error").hidden = false;
  } finally {
    button.disabled = false;
  }
});
$("#choose-available-project").addEventListener("click", () => $("#project").focus());
$("#project").addEventListener("change", () => { $("#project-link-recovery").hidden = true; });
$("#refresh").addEventListener("click", () => {
  if (refreshing) return;
  if (adminSession && view === "activity") loadAdminActivity(adminSession);
  else refresh();
});
function switchProject(project, { sprint = "", fromHistory = false } = {}) {
  if (!fromHistory) {
    pendingDetail = null;
    attentionFilters = attentionFiltersFrom();
  }
  selectProjectWithSprintDraft(project);
  signature = "";
  syncManagementAccess();
  setNotice($("#planning-status"), "");
  clearIssueCreateNotice();
  clearFilters({ writeUrl: false });
  setSprintFilter(sprint, { writeUrl: false });
  activityExtra = [];
  activityCursor = null;
  activityLoaded = false;
  activityPageRequest = null;
  if (!fromHistory && $("#issue-dialog").open) $("#issue-dialog").close();
  renderProjectLoading();
  if (!fromHistory) updateUrl();
  // If the previous refresh is still pending it will discard its response. The
  // next refresh starts as soon as that request settles, without overlapping.
  const wait = () => (refreshing ? setTimeout(wait, 50) : refresh());
  wait();
}
$("#project").addEventListener("change", () => switchProject($("#project").value));
window.addEventListener("popstate", () => {
  const route = boardLocationParams();
  const project = route.get("project") || "";
  const sprint = route.get("sprint") || "";
  const nextView = workspaceView(route);
  if (!snapshot) {
    // Keep unauthenticated navigation local until the user signs in again.
    syncLocalAccountLink(route);
    view = nextView;
    selectedProject = project;
    attentionFilters = nextView === "attention" ? attentionFiltersFrom(route) : attentionFiltersFrom();
    setSprintFilter(sprint, { writeUrl: false });
    pendingDetail = linkedIssue(route);
    return;
  }
  const projectChanged = project !== selectedProject;
  const linked = linkedIssue(route);
  const linkedTraversal = view === "attention" || nextView === "attention" || detailSubmission ||
    linked?.submission || history.state?.submissionRoute;
  const detailChanged = linkedTraversal &&
    (projectChanged || (linked?.key ?? null) !== detailKey || (linked?.submission ?? null) !== detailSubmission);
  const dialog = $("#issue-dialog");
  if (detailChanged && dialog.open) {
    if (!canDismissDraft(dialog, "Discard unsaved changes to this issue?")) {
      history.pushState(detailHistoryEntry, "", workspaceUrl(detailKey, detailSubmission));
      return;
    }
    dismissDetailForNavigation(dialog);
  }
  view = nextView;
  if (nextView === "attention") attentionFilters = attentionFiltersFrom(route);
  else if (projectChanged) attentionFilters = attentionFiltersFrom();
  pendingDetail = detailChanged && (projectChanged || !hasSelectedSnapshot()) ? linked : null;
  if (projectChanged) {
    switchProject(project, { sprint, fromHistory: true });
  } else {
    setSprintFilter(sprint, { writeUrl: false });
    updateSelectors();
    render();
  }
  if (detailChanged && linked && !pendingDetail) openLinkedIssue(linked);
});
["search", "assignee", "kind"].forEach((id) =>
  $(`#${id}`).addEventListener(id === "search" ? "input" : "change", render),
);
$("#sprint").addEventListener("change", (event) => {
  setSprintFilter(event.target.value);
  render();
});
function applyAttentionFilters() {
  if (view !== "attention" || !hasSelectedSnapshot()) return;
  updateUrl({ push: true });
  renderAttention();
}
$("#attention-sprint").addEventListener("change", (event) => {
  setSprintFilter(event.target.value, { writeUrl: false });
  applyAttentionFilters();
});
for (const name of ["reason", "owner", "sort"]) {
  $(`#attention-${name}`).addEventListener("change", (event) => {
    attentionFilters = { ...attentionFilters, [name]: event.target.value };
    applyAttentionFilters();
  });
}
$("#attention-reset").addEventListener("click", () => {
  attentionFilters = attentionFiltersFrom();
  setSprintFilter("", { writeUrl: false });
  applyAttentionFilters();
  $("#attention-sprint").focus();
});
$("#open-only").addEventListener("change", render);
$("#clear-filters").addEventListener("click", () => {
  clearFilters();
  render();
  $("#search").focus();
});
document
  .querySelectorAll("[data-view]")
  .forEach((button) =>
    button.addEventListener("click", () => setView(button.dataset.view)),
  );
const issueDialog = $("#issue-dialog");
const canCloseDetail = () =>
  canDismissDraft(issueDialog, "Discard unsaved changes to this issue?");
$("#close-detail").addEventListener("click", () => {
  if (canCloseDetail()) issueDialog.close();
});
issueDialog.addEventListener("cancel", (event) => {
  if (!canCloseDetail()) event.preventDefault();
});
$("#detail-content").addEventListener("input", (event) => {
  const form = event.target.closest("form");
  if (form) {
    detailDraft++;
    form.dataset.dirty = "true";
  }
});
$("#detail-content").addEventListener("focusout", () => {
  const issue = detailKey;
  const version = detailVersion;
  // A move to another control in the same editor is not leaving it.
  queueMicrotask(() => {
    if (!issue || issue !== detailKey || version !== detailVersion || !issueDialog.open) return;
    if ($("#detail-stale").hidden || focusedDetailEditor() ||
        $("#detail-content form[data-dirty], #detail-content form[data-saving]")) return;
    void refreshDetail();
  });
});
$("#reload-issue").addEventListener("click", () => {
  if (detailReload?.version === detailVersion || $("#detail-content form[data-saving]")) return;
  if ($("#detail-content form[data-dirty]") && !confirm("Discard unsaved edits and reload this issue?")) return;
  issueActionNotice = "";
  refreshDetail({ discardEdits: true });
});
issueDialog.addEventListener("click", (event) => {
  if (
    event.target === issueDialog &&
    event.clientX < issueDialog.getBoundingClientRect().left &&
    canCloseDetail()
  )
    issueDialog.close();
});
issueDialog.addEventListener("close", () => {
  const movedByHistory = detailClosedByHistory;
  detailClosedByHistory = false;
  if (issueDialog.open) return;
  const opener = detailOpener;
  detailOpener = null;
  const backToAttention = view === "attention" && history.state?.attentionIssue && detailKey && hasSelectedSnapshot();
  detailKey = null;
  detailSubmission = null;
  detail = null;
  detailVersion++;
  if (!movedByHistory) {
    if (backToAttention) history.back();
    else updateUrl();
  }

  // Native dialog focus restoration succeeds when the original node survives.
  // A live board render can detach it; recover only if focus was otherwise lost.
  const focused = document.activeElement;
  if (!opener || opener.project !== selectedProject || opener.auth !== authVersion || opener.view !== view ||
      (focused && focused !== document.body && !issueDialog.contains(focused))) return;
  if (view === "attention") {
    const link = [...$("#content").querySelectorAll("[data-attention-issue]")]
      .find((candidate) => candidate.dataset.attentionIssue === opener.key);
    (link || $('[data-view="attention"]'))?.focus();
    return;
  }
  const board = $("#content .board");
  const card = [...(board?.querySelectorAll(".issue-card") ?? [])]
    .find((candidate) => candidate.dataset.focus === opener.key && candidate.getClientRects().length);
  (card || board || $("#search"))?.focus();
});
$("#board-summary-toggle").addEventListener("click", (event) => {
  const button = event.currentTarget;
  button.setAttribute("aria-expanded", String(button.getAttribute("aria-expanded") !== "true"));
});
$("#board-status-jump").addEventListener("change", (event) => {
  const selector = event.currentTarget;
  const board = $(".board");
  if (board && selector.value) jumpBoardToStatus(board, selector.value);
  selector.value = "";
});
setInterval(() => {
  const every = streamLive ? 15000 : 3000;
  if (!document.hidden && Date.now() - lastRefresh >= every) refresh();
}, 1000);
setInterval(updateLeases, 1000);
document.addEventListener("visibilitychange", () => {
  if (!document.hidden) refresh();
});
async function restoreHumanBoardSession() {
  const version = authVersion;
  const binding = sessionStorage.getItem("workboard-human-binding");
  if (!binding) return authPrompt();
  try {
    const { human } = await api("/api/session", "", null, binding);
    if (version !== authVersion) return;
    if (["board_viewer", "board_operator"].includes(human?.role)) {
      humanBoardSession = { ...human, binding };
      return refresh();
    }
  } catch {
    // Not signed in as a board viewer; leave other credentials untouched.
  }
  if (version === authVersion) authPrompt();
}
const hasLocalAccounts = document.body.hasAttribute("data-human-auth");
$("#local-account-option").hidden = !hasLocalAccounts;
async function connectDashboard() {
  const version = authVersion;
  if (managerLogin) {
    try {
      const response = await fetch("/login/manager/bootstrap", {
        method: "POST", cache: "no-store", redirect: "error",
      });
      if (response.ok) {
        const { session } = await response.json();
        if (typeof session === "string" && /^wbs_[A-Za-z0-9_-]{43}$/.test(session)) {
          const identity = await api("/api/session", session, null);
          if (version !== authVersion) return;
          if (identity.role === "board_viewer") {
            token = managerSession = session;
            sessionStorage.removeItem("workboard-key");
            sessionStorage.removeItem("workboard-human-binding");
            applyIdentity(identity, version);
            return refresh();
          }
        }
      }
    } catch {
      // No handoff in this browser. Keep the normal manual sign-in flow.
    }
  }
  if (version !== authVersion) return;
  if (token) return refresh();
  if (hasLocalAccounts) return restoreHumanBoardSession();
  authPrompt();
}
connectDashboard();

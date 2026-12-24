const $ = (id) => document.getElementById(id);
const form = $("human-login");
const enrollment = $("human-enrollment");
const logout = $("human-logout");
const older = $("human-older");
let active = null;
let busy = false;

function notice(message = "", tone = "error") {
  const target = $("human-error");
  target.textContent = message;
  target.hidden = !message;
  target.className = tone === "success" ? "human-success" : "error-banner";
  target.setAttribute("role", tone === "success" ? "status" : "alert");
}
function loginPrompt(message = "", tone = "error") {
  active = null;
  sessionStorage.removeItem("workboard-human-binding");
  $("human-view").hidden = true;
  $("human-rows").replaceChildren();
  $("human-identity").textContent = "";
  $("human-status").textContent = "";
  older.hidden = true;
  enrollment.hidden = true;
  form.hidden = false;
  notice(message, tone);
  $("human-username").focus();
}
function request(path, options = {}) {
  return fetch(`/api/human/${path}`, {
    cache: "no-store", credentials: "same-origin", redirect: "error", signal: AbortSignal.timeout(15000), ...options,
  });
}
async function initialPrompt(message = "") {
  try {
    const response = await request("enrollment");
    const result = response.ok ? await response.json() : null;
    if (result?.pending === true) {
      form.hidden = true;
      enrollment.hidden = false;
      notice(message);
      $("owner-code").focus();
      return;
    }
  } catch { /* Existing sign-in remains available. */ }
  loginPrompt(message);
}

enrollment.addEventListener("submit", async (event) => {
  event.preventDefault();
  if (busy || enrollment.hidden) return;
  const button = enrollment.querySelector('button[type="submit"]');
  const username = $("owner-username").value;
  const code = $("owner-code");
  const password = $("owner-password");
  const data = JSON.stringify({code:code.value, username, password:password.value});
  busy = button.disabled = true;
  code.value = password.value = "";
  try {
    const response = await request("enroll", {method:"POST",headers:{"Content-Type":"application/json"},body:data});
    if (response.status === 201) {
      loginPrompt("Owner account created. Sign in with your new credentials.", "success");
      $("human-username").value = username;
      $("human-password").focus();
      return;
    }
  } catch { /* Read the setup state before advising another attempt. */ }
  finally { busy = button.disabled = false; }
  await initialPrompt("Could not confirm owner enrollment. If the account was created, sign in; otherwise check your code or renew it locally.");
});

async function load(state, append = false) {
  if (state !== active || state.loading) return;
  state.loading = true;
  older.disabled = true;
  $("human-status").textContent = "Loading…";
  const accounts = state.role === "account_admin";
  try {
    const response = await request(accounts ? "accounts" : `activity${append ? `?before=${encodeURIComponent(state.before)}` : ""}`, {
      headers: { "X-Workboard-Session-Binding": state.binding },
    });
    if (state !== active || busy) return;
    if (response.status === 401 || response.status === 403) return loginPrompt("Your sign-in is no longer valid.");
    if (!response.ok) throw new Error();
    const data = await response.json();
    if (state !== active || busy) return;
    const list = $("human-rows");
    const rows = (accounts ? data.accounts : data.events).map((item) => {
      const row = document.createElement("li");
      row.className = "event";
      row.textContent = accounts ? `${item.username} · ${item.role.replaceAll("_", " ")} · ${item.enabled ? "enabled" : "disabled"}`
        : `${new Date(item.created_at * 1000).toLocaleString()} · ${item.actor} · ${item.action}${item.issue ? ` · ${item.issue}` : ""}`;
      return row;
    });
    if (append) list.append(...rows);
    else list.replaceChildren(...rows);
    state.before = data.next_before;
    older.hidden = state.before == null;
    $("human-status").textContent = list.children.length ? `${list.children.length} shown.` : "Nothing to show yet.";
  } catch {
    if (state === active) $("human-status").textContent = "Could not load results. Reload to try again.";
  } finally {
    state.loading = false;
    older.disabled = false;
  }
}
async function restore(initial = false) {
  const previous = active;
  if (busy || (!initial && !previous)) return;
  const binding = previous?.binding ?? sessionStorage.getItem("workboard-human-binding");
  if (!binding) return initialPrompt();
  try {
    const response = await request("session", { headers: { "X-Workboard-Session-Binding": binding } });
    if (previous !== active || busy) return;
    if (response.status === 401 || response.status === 403) {
      loginPrompt("Your sign-in is no longer valid.");
      if (initial && !previous) await initialPrompt("Your previous sign-in is no longer valid.");
      return;
    }
    if (!response.ok) throw new Error();
    const { human, binding: confirmed } = await response.json();
    if (previous !== active || busy || binding !== sessionStorage.getItem("workboard-human-binding")) return;
    if (confirmed !== binding || !human) return loginPrompt("Your sign-in is no longer valid.");
    if (previous) return;
    if (["board_viewer", "board_operator"].includes(human.role)) {
      sessionStorage.removeItem("workboard-key");
      const bookmark = boardBookmark.fromHash(location.hash);
      location.replace(`/${boardBookmark.fragment(bookmark)}`);
      return;
    }
    const admin = human.role === "account_admin";
    active = { ...human, binding };
    form.hidden = true;
    enrollment.hidden = true;
    $("human-view").hidden = false;
    $("human-identity").textContent = `Signed in as ${human.username}`;
    $("human-view-title").textContent = admin ? "Local accounts" : "Activity metadata";
    $("human-view-help").textContent = admin ? "Provision accounts and change access through the protected local Workboard CLI."
      : "This feed shows event metadata only, not issue content or event payloads.";
    notice();
    await load(active);
  } catch {
    if (previous === active && !busy && binding === sessionStorage.getItem("workboard-human-binding")) {
      loginPrompt("Local sign-in is unavailable.");
    }
  }
}
form.addEventListener("submit", async (event) => {
  event.preventDefault();
  if (busy) return;
  const button = form.querySelector('button[type="submit"]');
  const password = $("human-password");
  const data = JSON.stringify({ username: $("human-username").value, password: password.value });
  busy = button.disabled = true;
  password.value = "";
  notice();
  let signedIn = false;
  try {
    const response = await request("login", {method: "POST", headers: {"Content-Type": "application/json"}, body: data});
    const result = await response.json();
    if (response.ok && typeof result.binding === "string") {
      sessionStorage.setItem("workboard-human-binding", result.binding);
      signedIn = true;
    } else notice(result.error?.message || "Could not sign in.");
  } catch {
    notice("Could not sign in. Check the connection and try again.");
  } finally {
    busy = button.disabled = false;
  }
  if (signedIn) {
    form.hidden = true;
    await restore(true);
  } else password.focus();
});
logout.addEventListener("click", async () => {
  if (busy || !active) return;
  const { binding } = active;
  busy = logout.disabled = true;
  try {
    const response = await request("logout", { method: "POST", headers: { "X-Workboard-Session-Binding": binding } });
    if (response.status === 401 || response.status === 403) return loginPrompt("Your sign-in is no longer valid.");
    if (!response.ok) throw new Error();
    loginPrompt();
  } catch {
    notice("Sign-out could not be confirmed. Try again.");
  } finally {
    busy = logout.disabled = false;
  }
});
older.addEventListener("click", () => { if (active?.before != null && !busy) load(active, true); });
setInterval(() => { if (!document.hidden) restore(); }, 5000);
document.addEventListener("visibilitychange", () => { if (!document.hidden) restore(); });
restore(true);
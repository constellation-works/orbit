// One durable, frozen submission per browser tab. A lost response is retried
// with the same key, body and addressed URL; scope changes only hide its UI.
// The form is a native modal <dialog>: it paints in the top layer, so opening,
// resizing or dismissing it never changes the board's or dock's layout, and
// dismissing it never cancels a request already sent.
import { captureWorkspaceVisit, getHost, getServingHost, getWorkspace, pressHeaders, trapDialogFocus, onWorkspaceChange, taskHref, withHost, newTraceId, noteLostWrite, withTraceId, writeUnknownWords, TRACE_ID_HEADER } from './common.js';

const STORAGE = 'orbit.proposed-task.v1';
const $ = name => document.getElementById(`task-create-${name}`);

export function initTaskCreate({ getWorkspaces }) {
  let saved = null;
  let pending = false;
  let storageError = '';
  // The Workspace the user last picked by hand in this form. The scope's
  // default is written in code and never lands here, so a fresh form opened in
  // one workspace does not carry that default into All workspaces.
  let picked = '';
  try { saved = JSON.parse(sessionStorage.getItem(STORAGE) || 'null'); }
  catch { storageError = 'Saved submission is unavailable. Restore browser storage before creating a task.'; }
  const host = () => getHost() || getServingHost()?.name || null;
  // The serving host compares as null: a submission saved before /api/hosts
  // named it stored null, and must stay in scope once the name arrives.
  const hostKey = name => (name && name !== getServingHost()?.name ? name : null);
  const ownsScope = submission => hostKey(submission.host) === hostKey(host()) && (!getWorkspace() || submission.workspace === getWorkspace());
  const inScope = () => !saved || ownsScope(saved);
  const feedback = message => { $('feedback').textContent = message; };
  const persist = value => {
    // Saving must succeed before a request can begin, including on reload.
    if (value) sessionStorage.setItem(STORAGE, JSON.stringify(value));
    else sessionStorage.removeItem(STORAGE);
    saved = value;
  };
  const close = () => { if ($('panel').open) $('panel').close(); };
  const paint = () => {
    const foreign = !inScope();
    $('fields').disabled = pending || Boolean(saved);
    $('submit').disabled = pending || foreign || Boolean(saved?.receipt) || Boolean(storageError);
    $('submit').textContent = pending ? 'Creating…' : saved ? 'Retry saved submission' : 'Create proposed task';
    $('form').setAttribute('aria-busy', String(pending));
    $('success').hidden = !saved?.receipt || foreign;
    $('new').hidden = !saved?.receipt || foreign;
    if (foreign) {
      feedback(`An unresolved submission belongs to ${saved.host || 'this host'} / ${saved.workspace}. Return there to recover it before starting another proposal.`);
    } else if (saved?.receipt) {
      feedback('Task saved. It awaits approval.');
      $('success').textContent = `Open ${saved.receipt.id}`;
      $('success').href = taskHref(saved.receipt.id, { host: saved.host, workspace: saved.workspace });
    } else if (storageError) feedback(storageError);
  };
  const fill = () => {
    if (!saved || !inScope()) return;
    $('workspace').value = saved.workspace;
    $('title').value = saved.body.title;
    $('description').value = saved.body.description;
    $('complexity').value = saved.body.complexity;
    $('criteria').value = saved.body.acceptance_criteria.join('\n');
    if (pending) feedback('Creating proposed task…');
    else if (!saved.receipt) feedback('The saved submission may already exist. Retry to recover its original receipt.');
  };
  $('workspace').addEventListener('change', () => { picked = $('workspace').value; });
  $('open').addEventListener('click', () => {
    const select = $('workspace');
    select.replaceChildren();
    const placeholder = document.createElement('option');
    placeholder.value = ''; placeholder.textContent = 'Select a workspace';
    select.append(placeholder);
    for (const workspace of getWorkspaces().filter(row => row.status === 'active' && row.creation_binding)) {
      const option = document.createElement('option');
      option.value = workspace.id; option.textContent = workspace.name;
      select.append(option);
    }
    // Escape keeps a dismissed draft's Workspace that the user picked, whatever
    // Title holds. A scope default is not a pick, so it never carries over; the
    // header esc control resets the form first and clears the pick.
    select.value = getWorkspace() || picked;
    feedback('');
    fill(); paint();
    if (!$('panel').open) $('panel').showModal();
    $('open').setAttribute('aria-expanded', 'true');
    (saved ? $('feedback') : $('title')).focus();
  });
  // Escape and the header dismiss control close the native dialog, then focus
  // returns to New task. The header control discards an unsent draft.
  $('panel').addEventListener('close', () => {
    $('open').setAttribute('aria-expanded', 'false');
    const active = document.activeElement;
    if (!active || active === document.body || $('panel').contains(active)) $('open').focus();
  });
  $('panel').addEventListener('keydown', event => trapDialogFocus($('panel'), event));
  $('cancel').addEventListener('click', () => {
    if (!saved) { $('form').reset(); picked = ''; }
    close();
  });
  // Following the success link, or leaving Tasks, must not leave a modal over
  // the destination. The saved receipt stays available on reopening.
  $('success').addEventListener('click', close);
  window.addEventListener('hashchange', () => {
    if (!window.location.hash.startsWith('#tasks')) close();
  });
  $('new').addEventListener('click', () => {
    if (!saved?.receipt) return;
    try { persist(null); } catch (error) { feedback(error.message); return; }
    $('form').reset(); $('workspace').value = getWorkspace() || ''; picked = '';
    feedback(''); paint(); $('title').focus();
  });
  $('form').addEventListener('submit', async event => {
    event.preventDefault();
    if (pending || !inScope() || saved?.receipt || storageError) return;
    if (!saved) {
      const workspace = getWorkspaces().find(row => row.id === $('workspace').value && row.status === 'active');
      const title = $('title').value.trim();
      const criteria = $('criteria').value.split('\n').map(value => value.trim()).filter(Boolean);
      for (const field of ['title', 'criteria']) $(field).removeAttribute('aria-invalid');
      if (!title || !criteria.length || !workspace?.creation_binding || !$('complexity').value) {
        feedback('Select a workspace and complexity, enter a meaningful title and at least one acceptance criterion.');
        if (!title) $('title').setAttribute('aria-invalid', 'true');
        if (!criteria.length) $('criteria').setAttribute('aria-invalid', 'true');
        $('feedback').focus(); return;
      }
      const body = {
        request_id: crypto.randomUUID(), binding: workspace.creation_binding,
        title, description: $('description').value,
        complexity: $('complexity').value, acceptance_criteria: criteria,
      };
      try {
        persist({ host: host(), workspace: workspace.id,
          path: withHost(`/api/tasks/create?workspace=${encodeURIComponent(workspace.id)}`), body, uncertain: false });
      } catch { feedback('Browser storage is unavailable. The task was not submitted.'); return; }
    }
    const submission = saved;
    const visit = captureWorkspaceVisit();
    pending = true; feedback('Creating proposed task…'); paint();
    // Mark uncertainty durably BEFORE sending, so a reload during the request
    // keeps the frozen submission until a definitive answer clears it. An
    // authorization refusal on a retry is never proof of no commit: the
    // server checks authorization before the idempotent request_id lookup.
    const wasUncertain = submission.uncertain;
    let failure = '';
    let traceId = '';
    try {
      persist({ ...submission, uncertain: true });
      const headers = { 'accept': 'application/json', 'content-type': 'application/json', ...(await pressHeaders()) };
      traceId = newTraceId();
      const response = await fetch(submission.path, {
        method: 'POST', headers: { ...headers, [TRACE_ID_HEADER]: traceId },
        body: JSON.stringify(submission.body),
      });
      // Framework rejections (413, 415, …) are plain text, not JSON: read the
      // body as text first so a definitive refusal is recognised — and its
      // text shown — instead of dying as a JSON parse error that wedges the
      // saved submission with no way to discard it.
      const rawBody = await response.text();
      let receipt = null;
      try { receipt = rawBody ? JSON.parse(rawBody) : null; } catch { receipt = null; }
      if (!response.ok) {
        // A body-definitive refusal is a pure function of the frozen bytes,
        // so it proves this submission created nothing, on a first attempt
        // and on a retry alike, and the frozen copy goes. An environmental
        // refusal (401/403/404, or the typed workspace_unavailable refusal:
        // the destination workspace is missing/inactive in the live registry,
        // which can change between attempts and is checked before the
        // idempotent request_id lookup) on a retry of an uncertain submission
        // says nothing about the earlier attempt, so the frozen copy stays.
        const workspaceUnavailable = receipt?.code === 'workspace_unavailable';
        const clears = [400, 401, 403, 404, 405, 413, 415, 422].includes(response.status)
          && !(wasUncertain && [401, 403, 404].includes(response.status))
          && !(wasUncertain && workspaceUnavailable);
        if (clears || (workspaceUnavailable && !wasUncertain)) persist(null);
        throw new Error((receipt && receipt.error) || rawBody.trim() || `Request refused (HTTP ${response.status}).`);
      }
      if (!receipt) throw new Error('The creation receipt is incomplete. Retry the saved submission.');
      if (!receipt.id || receipt.workspace_id !== submission.workspace || receipt.request_id !== submission.body.request_id) {
        throw new Error('The creation receipt is incomplete. Retry the saved submission.');
      }
      persist({ ...submission, receipt });
    } catch (error) {
      noteLostWrite(error);
      const next = saved ? 'Keep this submission and retry to recover its receipt.' : 'Correct the fields and submit again.';
      failure = error.unconfirmed ? writeUnknownWords(next, traceId) : withTraceId(`${error.message} ${next}`, traceId);
    } finally {
      pending = false;
      // The visit that sent the request, or a dialog reopened over the same
      // frozen submission after a scope round trip (it reads Creating… until
      // this settles), shows the outcome. Another scope gets none of it.
      if (visit.isCurrent() || ($('panel').open && ownsScope(submission))) {
        if (failure) feedback(failure);
        paint();
      }
    }
  });
  onWorkspaceChange(() => {
    close();
    $('success').hidden = true;
    feedback('');
  });
}

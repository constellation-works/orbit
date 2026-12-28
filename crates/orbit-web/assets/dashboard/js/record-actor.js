// Write attribution shown in task, run, friction and decision details.
import { el } from './common.js';

export function recordActorName(actor, fallback = "") {
  if (!actor?.actor_kind) return fallback;
  if (actor.formation_room && actor.seat) return `${actor.formation_room} / ${actor.seat}`;
  return actor.seat || actor.formation_room || actor.label;
}

export function recordActorDetails(actor) {
  if (!actor?.actor_kind) return "";
  const identity = [actor.provider, actor.model].filter(Boolean).join(" / ");
  return [
    actor.crew,
    identity,
    actor.session_id && `session ${actor.session_id}`,
    actor.job_run_id,
    actor.task_id,
    actor.os_user && `os user ${actor.os_user}`,
  ].filter(Boolean).join(" · ");
}

export function recordActorValue(actor, fallback = "", context = "") {
  const details = [recordActorDetails(actor), context].filter(Boolean).join(" · ");
  return el("span", { class: "value" }, [
    el("span", { text: recordActorName(actor, fallback) }),
    details ? el("span", { class: "record-actor-detail", text: details }) : null,
  ]);
}

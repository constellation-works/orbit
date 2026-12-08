// Write attribution shown in task, run, friction and decision details.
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
  ].filter(Boolean).join(" · ");
}

export function recordActorText(actor, fallback = "") {
  return [recordActorName(actor, fallback), recordActorDetails(actor)].filter(Boolean).join(" · ");
}

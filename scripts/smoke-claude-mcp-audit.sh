# Shared audit evidence queries for the Claude MCP smoke wrappers.

smoke_audit_before_id() {
  local database=$1 before_id
  before_id=$(sqlite3 "$database" "SELECT COALESCE(MAX(id), 0) FROM audit_events;") || return
  if [[ ! "$before_id" =~ ^[0-9]+$ ]]; then
    echo "FAIL: audit database returned a non-numeric baseline id" >&2
    return 1
  fi
  printf '%s\n' "$before_id"
}

smoke_audit_read_pids() {
  local observed=$1 pids
  pids="$(grep -E '^[0-9]+$' "$observed" | sort -u | paste -sd, - || true)"
  if [[ -n "$pids" && ! "$pids" =~ ^[0-9]+(,[0-9]+)*$ ]]; then
    echo "FAIL: observation file contains invalid process IDs" >&2
    return 1
  fi
  printf '%s\n' "$pids"
}

smoke_audit_where() {
  local before_id=$1 pids=$2
  [[ "$before_id" =~ ^[0-9]+$ && "$pids" =~ ^[0-9]+(,[0-9]+)*$ ]] || return 1
  printf "id > %s AND subcommand='run-mcp' AND tool_name='orbit.task.list' AND status='success' AND exit_code=0 AND pid IN (%s)" \
    "$before_id" "$pids"
}

smoke_audit_count() {
  local database=$1 before_id=$2 pids=$3 where
  if [[ -z "$pids" ]]; then
    printf '0\n'
    return 0
  fi
  where=$(smoke_audit_where "$before_id" "$pids") || return
  sqlite3 "$database" "SELECT count(*) FROM audit_events WHERE $where;"
}

smoke_audit_display() {
  local database=$1 before_id=$2 pids=$3 columns=$4 limit=$5 where
  [[ -n "$pids" ]] || return 0
  where=$(smoke_audit_where "$before_id" "$pids") || return
  sqlite3 -header -column "$database" \
    "SELECT $columns FROM audit_events WHERE $where ORDER BY id DESC LIMIT $limit;"
}

import type { SessionResponse } from "./types";

/** Prefix for composite IDs of sessions federated from a remote `gato serve`
 *  daemon (`remote::<machine_host>::<remote_id>`). Mirrors
 *  `REMOTE_SESSION_ID_PREFIX` in `src/session/instance.rs`. */
export const REMOTE_SESSION_ID_PREFIX = "remote::";

export interface ParsedRemoteSessionId {
  host: string;
  remoteId: string;
}

function hasControlOrWhitespace(value: string): boolean {
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i);
    if (code <= 0x1f || (code >= 0x7f && code <= 0x9f)) {
      return true;
    }
  }
  return /\s/.test(value);
}

/** Mirrors `is_safe_remote_session_id` in `src/session/instance.rs`: rejects
 *  empty IDs, leading/trailing whitespace, path traversal, leading `-`, and
 *  control/whitespace characters. */
function isSafeRemoteSessionId(id: string): boolean {
  const trimmed = id.trim();
  if (
    trimmed.length === 0 ||
    trimmed !== id ||
    trimmed.length > 256 ||
    trimmed === "." ||
    trimmed === ".." ||
    trimmed.startsWith("-") ||
    trimmed.includes("..") ||
    trimmed.includes("/") ||
    trimmed.includes("\\")
  ) {
    return false;
  }
  return !hasControlOrWhitespace(trimmed);
}

/** Parse a federated remote session composite ID (`remote::<host>::<remote_id>`).
 *  Splits on the final `::` so hosts containing colons (e.g. `ubuntu@gpu:2222`)
 *  are preserved, while rejecting empty hosts, nested `remote::` prefixes, and
 *  unsafe remote session IDs. */
export function parseRemoteSessionId(id: string): ParsedRemoteSessionId | null {
  if (!id.startsWith(REMOTE_SESSION_ID_PREFIX)) return null;
  const rest = id.slice(REMOTE_SESSION_ID_PREFIX.length);
  const sep = rest.lastIndexOf("::");
  if (sep <= 0) return null;

  const host = rest.slice(0, sep);
  const remoteId = rest.slice(sep + 2);

  if (
    host.length === 0 ||
    host.trim() !== host ||
    hasControlOrWhitespace(host) ||
    host.includes(REMOTE_SESSION_ID_PREFIX)
  ) {
    return null;
  }

  if (!isSafeRemoteSessionId(remoteId)) {
    return null;
  }

  return { host, remoteId };
}

/** Return true when this session is federated from a remote `gato serve` daemon
 *  (as opposed to a local session or a locally-persisted raw SSH-tmux session). */
export function isFederatedRemoteSession(session: Pick<SessionResponse, "id" | "remote_machine_host">): boolean {
  return Boolean(session.remote_machine_host?.trim()) || parseRemoteSessionId(session.id) !== null;
}

/** Resolve the stable machine host key for a federated remote session, or null
 *  for local / raw SSH sessions. */
export function getRemoteMachineHost(session: Pick<SessionResponse, "id" | "remote_machine_host">): string | null {
  const host = session.remote_machine_host?.trim();
  if (host) return host;
  return parseRemoteSessionId(session.id)?.host ?? null;
}

/** Resolve the human-facing remote machine badge/group label (e.g. `"p16"`),
 *  preferring `remote_machine_label`, falling back to `remote_machine_host`,
 *  then the host segment of `remote::<host>::<remote_id>`. */
export function getRemoteMachineLabel(
  session: Pick<SessionResponse, "id" | "remote_machine_host" | "remote_machine_label">,
): string | null {
  const label = session.remote_machine_label?.trim();
  if (label) return label;
  return getRemoteMachineHost(session);
}

/** Return true only for locally-persisted raw SSH-tmux sessions (`ssh_host` set
 *  and NOT a federated remote daemon session). */
export function isRawSshSession(session: Pick<SessionResponse, "id" | "ssh_host" | "remote_machine_host">): boolean {
  return Boolean(session.ssh_host) && !isFederatedRemoteSession(session);
}

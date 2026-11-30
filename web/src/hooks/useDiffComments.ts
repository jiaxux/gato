import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { DiffComment, DiffCommentDraft, DiffCommentsStorageV1 } from "../components/diff/comments/types";
import { EMPTY_STORAGE, loadComments, saveComments } from "../components/diff/comments/storage";

export interface UseDiffCommentsResult {
  comments: DiffComment[];
  count: number;
  clearAfterSend: boolean;
  setClearAfterSend(v: boolean): void;
  introDraft: string;
  outroDraft: string;
  setIntroDraft(v: string): void;
  setOutroDraft(v: string): void;
  addComment(draft: DiffCommentDraft): DiffComment;
  updateComment(id: string, body: string): void;
  deleteComment(id: string): void;
  clearComments(): void;
}

/** Session-scoped comments store backed by localStorage. Comments
 *  persist across page reloads inside the same session and are wiped
 *  when the user explicitly clears them or after a successful send
 *  (when `clearAfterSend` is true). State only switches when the
 *  session id changes; if the active session changes we reload from
 *  storage so each session sees its own list. See #928. */
export function useDiffComments(sessionId: string | null): UseDiffCommentsResult {
  const [state, setState] = useState<DiffCommentsStorageV1>(() =>
    sessionId ? loadComments(sessionId) : { ...EMPTY_STORAGE },
  );

  // Track the latest state and whether it has unpersisted edits so save
  // operations flush dirty data on session switch / unmount / pagehide without
  // writing clean sessions or scheduling idle timers.
  const stateRef = useRef(state);
  const dirtyRef = useRef(false);
  const [trackedSessionId, setTrackedSessionId] = useState(sessionId);

  // Render-time sync: reload from storage when sessionId changes.
  if (sessionId !== trackedSessionId) {
    setTrackedSessionId(sessionId);
    setState(sessionId ? loadComments(sessionId) : { ...EMPTY_STORAGE });
  }

  // Debounced save to localStorage. A counter drives the effect so it re-runs
  // on edits; clean mounts/switches skip scheduling a write timer entirely.
  const [saveCounter, setSaveCounter] = useState(0);
  const debounceTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

  // Flush any pending dirty writes synchronously before tab close, hide,
  // session switch, or unmount. Because React runs all effect cleanups before
  // any new effect setups on commit, `stateRef.current` still holds the
  // outgoing session's latest edits when this cleanup runs on a session switch.
  useEffect(() => {
    if (!sessionId) return;
    const flush = () => {
      if (debounceTimerRef.current) {
        clearTimeout(debounceTimerRef.current);
        debounceTimerRef.current = null;
      }
      if (!dirtyRef.current) return;
      dirtyRef.current = false;
      saveComments(sessionId, stateRef.current);
    };
    window.addEventListener("beforeunload", flush);
    window.addEventListener("pagehide", flush);
    return () => {
      window.removeEventListener("beforeunload", flush);
      window.removeEventListener("pagehide", flush);
      flush();
    };
  }, [sessionId]);

  useEffect(() => {
    stateRef.current = state;
  }, [state]);

  useEffect(() => {
    if (!sessionId || !dirtyRef.current) return;
    debounceTimerRef.current = setTimeout(() => {
      debounceTimerRef.current = null;
      if (!dirtyRef.current) return;
      dirtyRef.current = false;
      saveComments(sessionId, stateRef.current);
    }, 200);
    return () => {
      if (debounceTimerRef.current) {
        clearTimeout(debounceTimerRef.current);
        debounceTimerRef.current = null;
      }
    };
  }, [sessionId, saveCounter]);

  const mutate = useCallback((updater: (prev: DiffCommentsStorageV1) => DiffCommentsStorageV1) => {
    const next = updater(stateRef.current);
    stateRef.current = next;
    dirtyRef.current = true;
    setState(next);
    setSaveCounter((c) => c + 1);
  }, []);

  const addComment = useCallback(
    (draft: DiffCommentDraft): DiffComment => {
      const created: DiffComment = {
        id: cryptoRandomId(),
        createdAt: new Date().toISOString(),
        ...draft,
      };
      mutate((s) => ({ ...s, comments: [...s.comments, created] }));
      return created;
    },
    [mutate],
  );

  const updateComment = useCallback(
    (id: string, body: string) => {
      const ts = new Date().toISOString();
      mutate((s) => ({
        ...s,
        comments: s.comments.map((c) => (c.id === id ? { ...c, body, updatedAt: ts } : c)),
      }));
    },
    [mutate],
  );

  const deleteComment = useCallback(
    (id: string) => {
      mutate((s) => ({
        ...s,
        comments: s.comments.filter((c) => c.id !== id),
      }));
    },
    [mutate],
  );

  const clearComments = useCallback(() => {
    mutate((s) => ({ ...s, comments: [] }));
  }, [mutate]);

  const setClearAfterSend = useCallback(
    (v: boolean) => {
      mutate((s) => ({ ...s, clearAfterSend: v }));
    },
    [mutate],
  );

  const setIntroDraft = useCallback(
    (v: string) => {
      mutate((s) => ({ ...s, introDraft: v }));
    },
    [mutate],
  );

  const setOutroDraft = useCallback(
    (v: string) => {
      mutate((s) => ({ ...s, outroDraft: v }));
    },
    [mutate],
  );

  return useMemo(
    () => ({
      comments: state.comments,
      count: state.comments.length,
      clearAfterSend: state.clearAfterSend,
      setClearAfterSend,
      introDraft: state.introDraft,
      outroDraft: state.outroDraft,
      setIntroDraft,
      setOutroDraft,
      addComment,
      updateComment,
      deleteComment,
      clearComments,
    }),
    [state, addComment, updateComment, deleteComment, clearComments, setClearAfterSend, setIntroDraft, setOutroDraft],
  );
}

function cryptoRandomId(): string {
  const cryptoObj = globalThis.crypto;
  if (typeof cryptoObj?.randomUUID === "function") {
    return cryptoObj.randomUUID();
  }
  if (typeof cryptoObj?.getRandomValues === "function") {
    const bytes = new Uint8Array(16);
    cryptoObj.getRandomValues(bytes);
    bytes[6] = (bytes[6]! & 0x0f) | 0x40;
    bytes[8] = (bytes[8]! & 0x3f) | 0x80;
    const hex = Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("");
    return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
  }
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

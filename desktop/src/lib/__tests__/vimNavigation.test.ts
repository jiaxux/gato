import { describe, expect, it, afterEach } from "vitest";
import {
  classifyVimNavShortcut,
  focusGatoPane,
  getActiveFocusPane,
  getOrderedSidebarSessionIds,
  isEditableElement,
  resolveHorizontalTarget,
  stepSessionId,
} from "../vimNavigation";

afterEach(() => {
  document.body.innerHTML = "";
});

describe("classifyVimNavShortcut", () => {
  it("maps Ctrl+H/J/K/L on macOS cleanly without colliding with Cmd+* shortcuts", () => {
    const cases: Array<[string, string, ReturnType<typeof classifyVimNavShortcut>]> = [
      ["h", "KeyH", "focus-left"],
      ["j", "KeyJ", "next-session"],
      ["k", "KeyK", "prev-session"],
      ["l", "KeyL", "focus-right"],
    ];
    for (const [key, code, expected] of cases) {
      expect(
        classifyVimNavShortcut(
          { type: "keydown", key, code, ctrlKey: true, metaKey: false, altKey: false, shiftKey: false },
          true
        )
      ).toBe(expected);

      // Cmd+H/J/K/L must NOT trigger Vim nav (Cmd+K is Command Palette, Cmd+H hides app)
      expect(
        classifyVimNavShortcut(
          { type: "keydown", key, code, ctrlKey: false, metaKey: true, altKey: false, shiftKey: false },
          true
        )
      ).toBeNull();

      // Ctrl+Shift+H/J/K/L is ignored
      expect(
        classifyVimNavShortcut(
          { type: "keydown", key: key.toUpperCase(), code, ctrlKey: true, metaKey: false, altKey: false, shiftKey: true },
          true
        )
      ).toBeNull();
    }
  });

  it("maps Ctrl+H/J/L and Alt+H/J/K/L on Linux/Windows without clobbering Ctrl+K palette", () => {
    expect(
      classifyVimNavShortcut(
        { type: "keydown", key: "h", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false },
        false
      )
    ).toBe("focus-left");
    expect(
      classifyVimNavShortcut(
        { type: "keydown", key: "j", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false },
        false
      )
    ).toBe("next-session");
    expect(
      classifyVimNavShortcut(
        { type: "keydown", key: "l", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false },
        false
      )
    ).toBe("focus-right");
    // Ctrl+K remains Command Palette on non-macOS
    expect(
      classifyVimNavShortcut(
        { type: "keydown", key: "k", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false },
        false
      )
    ).toBeNull();
    // Alt+K provides previous-session navigation on non-macOS
    expect(
      classifyVimNavShortcut(
        { type: "keydown", key: "k", ctrlKey: false, metaKey: false, altKey: true, shiftKey: false },
        false
      )
    ).toBe("prev-session");
  });

  it("ignores non-keydown events, IME composition, and unrelated Ctrl keys", () => {
    expect(
      classifyVimNavShortcut(
        { type: "keyup", key: "h", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false },
        true
      )
    ).toBeNull();
    expect(
      classifyVimNavShortcut(
        { type: "keydown", key: "j", ctrlKey: true, metaKey: false, altKey: false, shiftKey: false, isComposing: true },
        true
      )
    ).toBeNull();
    for (const k of ["c", "d", "p", "n", "b", "y", "r", "w", "u"]) {
      expect(
        classifyVimNavShortcut(
          { type: "keydown", key: k, ctrlKey: true, metaKey: false, altKey: false, shiftKey: false },
          true
        )
      ).toBeNull();
    }
  });
});

describe("resolveHorizontalTarget & stepSessionId", () => {
  it("moves across sidebar <-> primary <-> split regions cleanly", () => {
    expect(resolveHorizontalTarget("split", "left", true)).toBe("primary");
    expect(resolveHorizontalTarget("primary", "left", true)).toBe("sidebar");
    expect(resolveHorizontalTarget("sidebar", "left", true)).toBe("sidebar");

    expect(resolveHorizontalTarget("sidebar", "right", false)).toBe("primary");
    expect(resolveHorizontalTarget("primary", "right", false)).toBe("primary");
    expect(resolveHorizontalTarget("primary", "right", true)).toBe("split");
    expect(resolveHorizontalTarget("split", "right", true)).toBe("split");
  });

  it("steps session IDs with clean clamping at ends", () => {
    const ids = ["s1", "s2", "s3"];
    expect(stepSessionId(ids, "s1", 1)).toBe("s2");
    expect(stepSessionId(ids, "s3", 1)).toBe("s3");
    expect(stepSessionId(ids, "s3", -1)).toBe("s2");
    expect(stepSessionId(ids, "s1", -1)).toBe("s1");
    expect(stepSessionId(ids, null, 1)).toBe("s1");
    expect(stepSessionId(ids, null, -1)).toBe("s3");
    expect(stepSessionId([], "s1", 1)).toBeNull();
  });
});

describe("DOM focus helpers", () => {
  it("reads rendered sidebar DOM order and falls back when sidebar is collapsed", () => {
    document.body.innerHTML = `
      <div data-gato-pane="sidebar" tabindex="-1">
        <div data-session-id="b" tabindex="0">B</div>
        <div data-session-id="a" tabindex="0">A</div>
      </div>
    `;
    expect(
      getOrderedSidebarSessionIds([{ id: "a" }, { id: "b" }])
    ).toEqual(["b", "a"]);

    document.body.innerHTML = "";
    expect(
      getOrderedSidebarSessionIds([
        { id: "stopped", status: "Stopped" },
        { id: "running", status: "Running" },
        { id: "trashed", trashed_at: "2026-01-01" },
      ])
    ).toEqual(["running", "stopped"]);
  });

  it("focuses selected sidebar card, visible xterm textarea, or chat composer", () => {
    document.body.innerHTML = `
      <div data-gato-pane="sidebar" tabindex="-1">
        <div data-session-id="s1" tabindex="0">S1</div>
        <div data-session-id="s2" tabindex="0">S2</div>
      </div>
      <div data-gato-pane="primary" tabindex="-1">
        <div style="visibility: hidden">
          <textarea class="xterm-helper-textarea" id="hidden-term"></textarea>
        </div>
        <textarea data-gato-chat-composer="true" id="chat-input"></textarea>
      </div>
      <div data-gato-pane="split" tabindex="-1">
        <textarea class="xterm-helper-textarea" id="split-term"></textarea>
      </div>
    `;

    expect(focusGatoPane("sidebar", "s2")).toBe(true);
    expect(document.activeElement?.getAttribute("data-session-id")).toBe("s2");
    expect(getActiveFocusPane(document.activeElement, true)).toBe("sidebar");

    // Primary pane skips hidden xterm textarea and focuses visible chat composer
    expect(focusGatoPane("primary", "s2")).toBe(true);
    expect(document.activeElement?.id).toBe("chat-input");
    expect(getActiveFocusPane(document.activeElement, true)).toBe("primary");
    expect(isEditableElement(document.activeElement)).toBe(true);

    // Split pane focuses visible xterm textarea
    expect(focusGatoPane("split", "s2")).toBe(true);
    expect(document.activeElement?.id).toBe("split-term");
    expect(getActiveFocusPane(document.activeElement, true)).toBe("split");
  });
});

import { describe, expect, it } from "vitest";
import { canonicalAgentIconName, getAgentDisplayName, getAgentIconUrl, resolveSafeAgentIconUrl } from "../agentIcons";

describe("agentIcons", () => {
  it("normalizes canonical tool slugs and aliases", () => {
    expect(canonicalAgentIconName("antigravity")).toBe("antigravity");
    expect(canonicalAgentIconName("agy")).toBe("antigravity");
    expect(canonicalAgentIconName("claude-code")).toBe("claude");
    expect(canonicalAgentIconName("codex")).toBe("codex");
    expect(canonicalAgentIconName("github-copilot")).toBe("copilot");
    expect(canonicalAgentIconName("cursor-agent")).toBe("cursor");
    expect(canonicalAgentIconName("agent")).toBe("cursor");
    expect(canonicalAgentIconName("gemini")).toBe("gemini");
    expect(canonicalAgentIconName("kimi-code")).toBe("kimi");
    expect(canonicalAgentIconName("open-code")).toBe("opencode");
    expect(canonicalAgentIconName("qwen")).toBe("qwen");
    expect(canonicalAgentIconName("shell")).toBeNull();
    expect(canonicalAgentIconName("")).toBeNull();
    expect(canonicalAgentIconName(undefined)).toBeNull();
  });

  it("returns same-origin /agent-icons URLs and display names", () => {
    expect(getAgentIconUrl("agy")).toBe("/agent-icons/antigravity.png");
    expect(getAgentIconUrl("claude")).toBe("/agent-icons/claude.png");
    expect(getAgentIconUrl("shell")).toBeNull();
    expect(getAgentDisplayName("agy")).toBe("Antigravity");
    expect(getAgentDisplayName("github-copilot")).toBe("GitHub Copilot");
    expect(getAgentDisplayName("shell")).toBeNull();
  });

  it("validates icon URLs strictly and falls back to tool when icon is unsafe or missing", () => {
    expect(resolveSafeAgentIconUrl("/agent-icons/claude.png", null)).toBe("/agent-icons/claude.png");
    expect(resolveSafeAgentIconUrl("https://evil.example/a.png", "codex")).toBe("/agent-icons/codex.png");
    expect(resolveSafeAgentIconUrl("/agent-icons/../secret.png", "gemini")).toBe("/agent-icons/gemini.png");
    expect(resolveSafeAgentIconUrl("/agent-icons/unknown.png", null)).toBeNull();
    expect(resolveSafeAgentIconUrl("javascript:alert(1)", null)).toBeNull();
  });
});

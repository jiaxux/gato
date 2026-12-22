import { describe, expect, it } from "vitest";
import {
  getRemoteMachineHost,
  getRemoteMachineLabel,
  isFederatedRemoteSession,
  isRawSshSession,
  parseRemoteSessionId,
} from "../remoteSession";

describe("remoteSession helpers", () => {
  describe("parseRemoteSessionId", () => {
    it("parses standard remote::<host>::<remote_id> composite IDs", () => {
      expect(parseRemoteSessionId("remote::p16::fb44b305731d43a2")).toEqual({
        host: "p16",
        remoteId: "fb44b305731d43a2",
      });
      expect(parseRemoteSessionId("remote::gpu-box.tailnet::sess_01-abc.2")).toEqual({
        host: "gpu-box.tailnet",
        remoteId: "sess_01-abc.2",
      });
    });

    it("preserves colons in host specs using rsplit on ::", () => {
      expect(parseRemoteSessionId("remote::ubuntu@gpu-box:2222::fb44b305731d43a2")).toEqual({
        host: "ubuntu@gpu-box:2222",
        remoteId: "fb44b305731d43a2",
      });
    });

    it("rejects non-remote, malformed, nested, empty, or unsafe IDs", () => {
      expect(parseRemoteSessionId("fb44b305731d43a2")).toBeNull();
      expect(parseRemoteSessionId("remote::p16")).toBeNull();
      expect(parseRemoteSessionId("remote::::fb44b305731d43a2")).toBeNull();
      expect(parseRemoteSessionId("remote::p16::")).toBeNull();
      expect(parseRemoteSessionId("remote:: ::fb44b305731d43a2")).toBeNull();
      expect(parseRemoteSessionId("remote::p16 ::fb44b305731d43a2")).toBeNull();
      expect(parseRemoteSessionId("remote::remote::p16::fb44b305731d43a2")).toBeNull();
      expect(parseRemoteSessionId("remote::p16::remote::p17::fb44b305731d43a2")).toBeNull();
      expect(parseRemoteSessionId("remote::p16::../etc")).toBeNull();
      expect(parseRemoteSessionId("remote::p16::a/b")).toBeNull();
      expect(parseRemoteSessionId("remote::p16::a\\b")).toBeNull();
      expect(parseRemoteSessionId("remote::p16::-oProxyCommand=id")).toBeNull();
      expect(parseRemoteSessionId("remote::p16::id\nwhoami")).toBeNull();
      expect(parseRemoteSessionId("remote::p16:: fb44")).toBeNull();
      expect(parseRemoteSessionId(`remote::p16::${"a".repeat(257)}`)).toBeNull();
    });
  });

  describe("isFederatedRemoteSession", () => {
    it("detects federated sessions by composite ID or remote_machine_host", () => {
      expect(isFederatedRemoteSession({ id: "remote::p16::fb44b305731d43a2" })).toBe(true);
      expect(isFederatedRemoteSession({ id: "local-id", remote_machine_host: "p16" })).toBe(true);
      expect(isFederatedRemoteSession({ id: "local-id" })).toBe(false);
      expect(isFederatedRemoteSession({ id: "remote::bad::../etc" })).toBe(false);
    });
  });

  describe("getRemoteMachineLabel & getRemoteMachineHost", () => {
    it("prefers remote_machine_label, then remote_machine_host, then parsed ID host", () => {
      expect(
        getRemoteMachineLabel({
          id: "remote::ubuntu@p16:2222::abc123",
          remote_machine_host: "ubuntu@p16:2222",
          remote_machine_label: "p16",
        }),
      ).toBe("p16");
      expect(
        getRemoteMachineLabel({
          id: "remote::ubuntu@p16:2222::abc123",
          remote_machine_host: "ubuntu@p16:2222",
        }),
      ).toBe("ubuntu@p16:2222");
      expect(getRemoteMachineLabel({ id: "remote::p16::abc123" })).toBe("p16");
      expect(getRemoteMachineLabel({ id: "local-1" })).toBeNull();

      expect(
        getRemoteMachineHost({
          id: "remote::ubuntu@p16:2222::abc123",
          remote_machine_host: "ubuntu@p16:2222",
        }),
      ).toBe("ubuntu@p16:2222");
      expect(getRemoteMachineHost({ id: "remote::p16::abc123" })).toBe("p16");
      expect(getRemoteMachineHost({ id: "local-1" })).toBeNull();
    });
  });

  describe("isRawSshSession", () => {
    it("returns true only for raw ssh_host sessions and false for federated remote sessions", () => {
      expect(isRawSshSession({ id: "local-ssh-1", ssh_host: "gpu-box" })).toBe(true);
      expect(isRawSshSession({ id: "local-1" })).toBe(false);
      expect(
        isRawSshSession({
          id: "remote::p16::fb44b305731d43a2",
          ssh_host: "p16",
          remote_machine_host: "p16",
        }),
      ).toBe(false);
      expect(isRawSshSession({ id: "remote::p16::fb44b305731d43a2", ssh_host: "p16" })).toBe(false);
    });
  });
});

// @vitest-environment jsdom

import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, waitFor } from "@testing-library/react";
import { RemoteMachinesModal } from "../RemoteMachinesModal";
import type { RemoteMachineStatus, SshHostEntry } from "../../../lib/ipc";

const SAMPLE_SSH_HOSTS: SshHostEntry[] = [
  {
    alias: "gpu-box",
    label: "gpu-box (ubuntu@10.0.0.42)",
    hostname: "10.0.0.42",
    user: "ubuntu",
    port: 22,
    recent: true,
  },
  {
    alias: "dev-cluster",
    label: "dev-cluster (jixing@10.0.0.99:2222)",
    hostname: "10.0.0.99",
    user: "jixing",
    port: 2222,
    recent: false,
  },
];

const SAMPLE_MACHINES: RemoteMachineStatus[] = [
  {
    host: "gpu-box",
    label: "GPU Box",
    auto_connect: true,
    status: "connected",
    mode: "daemon",
    session_count: 3,
    remote_hostname: "gpu-01",
    remote_bin: "/home/ubuntu/.local/bin/gato",
    error: null,
  },
  {
    host: "staging-vm",
    label: "staging-vm",
    auto_connect: false,
    status: "error",
    mode: "none",
    session_count: 0,
    error: "Permission denied (publickey)",
  },
];

afterEach(() => {
  cleanup();
});

describe("RemoteMachinesModal", () => {
  it("renders nothing when closed", () => {
    const { container } = render(
      <RemoteMachinesModal
        open={false}
        machines={[]}
        sshHosts={SAMPLE_SSH_HOSTS}
        onClose={vi.fn()}
        onConnect={vi.fn()}
        onDisconnect={vi.fn()}
        onRemove={vi.fn()}
        onSetAutoConnect={vi.fn()}
        onSyncAll={vi.fn()}
      />
    );
    expect(container.innerHTML).toBe("");
  });

  it("connects custom host with label and auto-connect preference", async () => {
    const onConnect = vi.fn().mockResolvedValue(SAMPLE_MACHINES[0]);
    const onRefreshSshHosts = vi.fn().mockResolvedValue(undefined);

    const { getByLabelText, getByRole, getByText } = render(
      <RemoteMachinesModal
        open={true}
        machines={[]}
        sshHosts={SAMPLE_SSH_HOSTS}
        onClose={vi.fn()}
        onConnect={onConnect}
        onDisconnect={vi.fn()}
        onRemove={vi.fn()}
        onSetAutoConnect={vi.fn()}
        onSyncAll={vi.fn()}
        onRefreshSshHosts={onRefreshSshHosts}
      />
    );

    expect(onRefreshSshHosts).toHaveBeenCalledTimes(1);
    expect(getByText("No remote machines connected yet")).toBeTruthy();

    fireEvent.change(getByLabelText("SSH host"), {
      target: { value: "ubuntu@ml-server:2222" },
    });
    fireEvent.change(getByLabelText("Machine label"), {
      target: { value: "ML Server" },
    });

    fireEvent.click(getByRole("button", { name: /Connect & Sync/i }));

    await waitFor(() => {
      expect(onConnect).toHaveBeenCalledWith(
        "ubuntu@ml-server:2222",
        "ML Server",
        true
      );
    });
  });

  it("filters configured hosts out of ~/.ssh/config quick-connect chips and connects on click", async () => {
    const onConnect = vi.fn().mockResolvedValue({
      host: "dev-cluster",
      label: "dev-cluster",
      auto_connect: true,
      status: "connected",
      mode: "daemon",
      session_count: 1,
    });

    const { queryByRole, getByRole } = render(
      <RemoteMachinesModal
        open={true}
        machines={SAMPLE_MACHINES}
        sshHosts={SAMPLE_SSH_HOSTS}
        onClose={vi.fn()}
        onConnect={onConnect}
        onDisconnect={vi.fn()}
        onRemove={vi.fn()}
        onSetAutoConnect={vi.fn()}
        onSyncAll={vi.fn()}
      />
    );

    // `gpu-box` is already configured, so only `dev-cluster` appears in Quick Connect chips.
    expect(queryByRole("button", { name: /^gpu-box$/i })).toBeNull();
    const chip = getByRole("button", { name: /^dev-cluster$/i });
    fireEvent.click(chip);

    await waitFor(() => {
      expect(onConnect).toHaveBeenCalledWith("dev-cluster", "dev-cluster", true);
    });
  });

  it("supports toggling auto-connect, disconnecting, reconnecting, removing, syncing, and Escape close", async () => {
    const onClose = vi.fn();
    const onConnect = vi.fn().mockResolvedValue(SAMPLE_MACHINES[1]);
    const onDisconnect = vi.fn().mockResolvedValue(undefined);
    const onRemove = vi.fn().mockResolvedValue(undefined);
    const onSetAutoConnect = vi.fn().mockResolvedValue(undefined);
    const onSyncAll = vi.fn().mockResolvedValue(undefined);

    const { getByTestId, getByRole, getByText } = render(
      <RemoteMachinesModal
        open={true}
        machines={SAMPLE_MACHINES}
        sshHosts={SAMPLE_SSH_HOSTS}
        onClose={onClose}
        onConnect={onConnect}
        onDisconnect={onDisconnect}
        onRemove={onRemove}
        onSetAutoConnect={onSetAutoConnect}
        onSyncAll={onSyncAll}
      />
    );

    expect(getByText(/Connected · 3 sessions · live tunnel/)).toBeTruthy();
    expect(getByText("Permission denied (publickey)")).toBeTruthy();

    // Toggle Auto-connect off for gpu-box
    const autoSwitch = getByRole("switch", { name: "Auto-connect gpu-box" });
    expect(autoSwitch.getAttribute("aria-checked")).toBe("true");
    fireEvent.click(autoSwitch);
    expect(onSetAutoConnect).toHaveBeenCalledWith("gpu-box", false);

    // Disconnect gpu-box
    const gpuRow = getByTestId("remote-machine-row-gpu-box");
    const disconnectBtn = gpuRow.querySelector("button:nth-of-type(2)");
    expect(disconnectBtn?.textContent).toContain("Disconnect");
    fireEvent.click(disconnectBtn!);
    await waitFor(() => {
      expect(onDisconnect).toHaveBeenCalledWith("gpu-box");
    });

    // Reconnect errored staging-vm
    const stagingRow = getByTestId("remote-machine-row-staging-vm");
    const reconnectBtn = stagingRow.querySelector("button:nth-of-type(2)");
    expect(reconnectBtn?.textContent).toContain("Connect");
    fireEvent.click(reconnectBtn!);
    await waitFor(() => {
      expect(onConnect).toHaveBeenCalledWith("staging-vm", "staging-vm", false);
    });

    // Remove staging-vm
    fireEvent.click(getByRole("button", { name: "Remove staging-vm" }));
    await waitFor(() => {
      expect(onRemove).toHaveBeenCalledWith("staging-vm");
    });

    // Sync all
    fireEvent.click(getByRole("button", { name: /^Sync$/i }));
    await waitFor(() => {
      expect(onSyncAll).toHaveBeenCalledTimes(1);
    });

    // Escape closes modal
    fireEvent.keyDown(window, { key: "Escape" });
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it("deduplicates rapid double-submits, preserves inputs on failed connect, and disables Auto switch while busy", async () => {
    let resolveConnect!: (v: RemoteMachineStatus | null) => void;
    const onConnect = vi.fn().mockImplementation(
      () =>
        new Promise<RemoteMachineStatus | null>((resolve) => {
          resolveConnect = resolve;
        })
    );
    let resolveRemove!: () => void;
    const onRemove = vi.fn().mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          resolveRemove = resolve;
        })
    );
    let resolveAuto!: () => void;
    const onSetAutoConnect = vi.fn().mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          resolveAuto = resolve;
        })
    );

    const { getByLabelText, getByRole } = render(
      <RemoteMachinesModal
        open={true}
        machines={SAMPLE_MACHINES}
        sshHosts={SAMPLE_SSH_HOSTS}
        onClose={vi.fn()}
        onConnect={onConnect}
        onDisconnect={vi.fn()}
        onRemove={onRemove}
        onSetAutoConnect={onSetAutoConnect}
        onSyncAll={vi.fn()}
      />
    );

    const hostInput = getByLabelText("SSH host") as HTMLInputElement;
    const labelInput = getByLabelText("Machine label") as HTMLInputElement;
    const form = hostInput.closest("form")!;

    // Rapid double form submit (e.g., pressing Enter twice) invokes onConnect only once
    fireEvent.change(hostInput, { target: { value: "bad-host" } });
    fireEvent.change(labelInput, { target: { value: "Bad Host" } });
    fireEvent.submit(form);
    fireEvent.submit(form);
    expect(onConnect).toHaveBeenCalledTimes(1);

    // Resolving with status: "error" must preserve both inputs so user can fix typos
    resolveConnect({
      host: "bad-host",
      label: "Bad Host",
      auto_connect: true,
      status: "error",
      mode: "none",
      session_count: 0,
      error: "Connection refused",
    });
    await waitFor(() => {
      expect(
        (getByRole("button", { name: /Connect & Sync/i }) as HTMLButtonElement)
          .disabled
      ).toBe(false);
    });
    expect(hostInput.value).toBe("bad-host");
    expect(labelInput.value).toBe("Bad Host");

    // Successful connect clears inputs ONLY if the user hasn't started typing another host
    fireEvent.submit(form);
    fireEvent.change(hostInput, { target: { value: "next-host" } });
    resolveConnect({
      host: "bad-host",
      label: "Bad Host",
      auto_connect: true,
      status: "connected",
      mode: "daemon",
      session_count: 2,
      error: null,
    });
    await waitFor(() => {
      expect(onConnect).toHaveBeenCalledTimes(2);
    });
    expect(hostInput.value).toBe("next-host");

    // Rapid clicks on Auto switch are deduplicated while in-flight
    const autoGpu = getByRole("switch", {
      name: "Auto-connect gpu-box",
    }) as HTMLButtonElement;
    fireEvent.click(autoGpu);
    fireEvent.click(autoGpu);
    expect(onSetAutoConnect).toHaveBeenCalledTimes(1);
    expect(autoGpu.disabled).toBe(true);
    resolveAuto();
    await waitFor(() => {
      expect(autoGpu.disabled).toBe(false);
    });

    // While Remove is in-flight for staging-vm, its Auto switch is disabled too
    const autoStaging = getByRole("switch", {
      name: "Auto-connect staging-vm",
    }) as HTMLButtonElement;
    fireEvent.click(getByRole("button", { name: "Remove staging-vm" }));
    expect(autoStaging.disabled).toBe(true);
    fireEvent.click(autoStaging);
    expect(onSetAutoConnect).toHaveBeenCalledTimes(1);
    resolveRemove();
    await waitFor(() => {
      expect(autoStaging.disabled).toBe(false);
    });
  });

  it("renders amber needs_login state with gato ssh login hint and linger_warning banners", () => {
    const machinesWithLoginAndLinger: RemoteMachineStatus[] = [
      {
        host: "corp-mfa",
        label: "Corp MFA",
        auto_connect: true,
        status: "needs_login",
        mode: "none",
        session_count: 0,
        needs_login: true,
        error: "Interactive SSH login required",
      },
      {
        host: "linux-gpu",
        label: "Linux GPU",
        auto_connect: true,
        status: "connected",
        mode: "daemon",
        session_count: 2,
        linger_status: "no",
        linger_warning:
          "systemd linger is disabled on linux-gpu; remote sessions may stop when SSH disconnects. Run on linux-gpu: sudo loginctl enable-linger $USER",
      },
      {
        host: "healthy-box",
        label: "Healthy Box",
        auto_connect: true,
        status: "connected",
        mode: "daemon",
        session_count: 1,
        linger_status: "yes",
        linger_warning: null,
      },
    ];

    const { getByTestId, queryByTestId, getByText } = render(
      <RemoteMachinesModal
        open={true}
        machines={machinesWithLoginAndLinger}
        sshHosts={[]}
        onClose={vi.fn()}
        onConnect={vi.fn()}
        onDisconnect={vi.fn()}
        onRemove={vi.fn()}
        onSetAutoConnect={vi.fn()}
        onSyncAll={vi.fn()}
      />
    );

    // MFA / needs_login surfaces amber indicator + exact `gato ssh login <host>` command
    expect(getByText("Interactive login / MFA required")).toBeTruthy();
    const loginHint = getByTestId("remote-machine-login-hint-corp-mfa");
    expect(loginHint.textContent).toContain("gato ssh login corp-mfa");

    const mfaRow = getByTestId("remote-machine-row-corp-mfa");
    const statusDot = mfaRow.querySelector("span.rounded-full") as HTMLElement | null;
    expect(statusDot?.style.backgroundColor).toBe("var(--gato-waiting)");

    // Linger warning displays when `linger_warning` is set, and is omitted when healthy
    const lingerBanner = getByTestId("remote-machine-linger-warning-linux-gpu");
    expect(lingerBanner.textContent).toContain("sudo loginctl enable-linger $USER");
    expect(queryByTestId("remote-machine-linger-warning-healthy-box")).toBeNull();
    expect(queryByTestId("remote-machine-login-hint-healthy-box")).toBeNull();
  });
});

/** Status indicator dot background class for agent/session statuses. */
export function statusDotClass(status: string): string {
  switch (status.toLowerCase()) {
    case "running":
    case "active":
    case "starting":
      return "bg-status-running";
    case "waiting":
      return "bg-status-waiting";
    case "idle":
      return "bg-status-idle";
    case "error":
      return "bg-status-error";
    default:
      return "bg-text-dim";
  }
}

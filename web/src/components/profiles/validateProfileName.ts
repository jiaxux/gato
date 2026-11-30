/** Client-side profile name validator matching the server's rules. */
export function validateProfileName(name: string): string | null {
  if (!name) return "Name is required";
  if (!/^[a-zA-Z0-9_-]+$/.test(name)) return "Only letters, digits, hyphens, and underscores";
  return null;
}

/** Only send the recipient's credentials to a canonical export on their active server. */
export function isLocalExport(raw: string, base: string): boolean {
  try {
    const url = new URL(raw);
    const server = new URL(base);
    const prefix = server.pathname.replace(/\/+$/, "") + "/templates/";
    return url.origin === server.origin && !url.username && !url.password &&
      url.pathname.startsWith(prefix) &&
      /^[0-9a-f-]{36}\/(wall-dev|charity)$/i.test(url.pathname.slice(prefix.length));
  } catch { return false; }
}

export function canvasLink(origin: string, base: string, id: string,
  format: "wall-dev" | "charity", password?: string): string {
  const url = new URL(origin);
  const target = new URL(base);
  target.search = target.hash = target.username = target.password = "";
  target.pathname = target.pathname.replace(/\/+$/, "") + "/templates/" + encodeURIComponent(id) + "/" + format;
  if (password?.trim()) target.searchParams.set("password", password.trim());
  url.searchParams.set(format === "charity" ? "charity" : "the_wall_dev", target.href);
  return url.href;
}

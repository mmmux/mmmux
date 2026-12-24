// Local methods whose runtime handler authorizes with Page Assist caller
// grants (endpoint_ref match). Mirrors the methods that receive
// `caller_page_assist_grants` in crates/mmmux/src/mcp.rs dispatch and the
// constants in crates/mmmux/src/progressive_skills.rs. The Edge forwards
// the caller's Page Assist grants only for these methods and only for the
// routed device; the runtime still enforces the endpoint match.
export const PAGE_SCOPED_LOCAL_METHODS: readonly string[] = Object.freeze([
  "mmmux.page_assist",
  "mmmux.browser_page.lifecycle",
  "mmmux.browser_page.action",
  "mmmux.doubao.image.generate",
  "mmmux.doubao.image.status",
]);

const PAGE_SCOPED_SET: ReadonlySet<string> = new Set(PAGE_SCOPED_LOCAL_METHODS);

export function isPageScopedLocalMethod(method: unknown): boolean {
  return typeof method === "string" && PAGE_SCOPED_SET.has(method);
}

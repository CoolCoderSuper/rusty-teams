// The inline reader uses Loop's signed-in session for document sync. Never
// change the editor DOM or copy its HTML, presence controls or account data.
(() => {
  if (window !== top ||
      !["https://loop.cloud.microsoft", "https://loop.microsoft.com"].includes(location.origin) ||
      !location.pathname.startsWith("/p/")) return;

  function runs(block) {
    return Array.from(block.querySelectorAll(".scriptor-textRun"), span => {
      const style = span.style;
      const link = span.closest('[role="link"], a');
      return {
        // Off-screen pages use content-visibility. innerText omits their runs.
        text: span.textContent,
        href: link?.getAttribute("href") || link?.title || "",
        bold: style.fontWeight === "bold" || Number(style.fontWeight) >= 600,
        italic: style.fontStyle === "italic",
        strike: style.textDecoration.includes("line-through")
      };
    });
  }

  function paragraph(node) {
    const item = node.querySelector("li");
    const check = node.querySelector('[role="checkbox"]');
    const heading = node.matches('[role="heading"]');
    return {
      runs: runs(node),
      heading: heading ? Number(node.getAttribute("aria-level")) || 1 : 0,
      level: Number(item?.getAttribute("aria-level")) || 0,
      number: item?.parentElement.matches("ol") ? Number(item.getAttribute("aria-posinset")) || 1 : 0,
      checked: check ? check.getAttribute("aria-checked") === "true" : null
    };
  }

  function snapshot(editor) {
    // A read-only title may have no textbox. The page's own title also
    // updates when a collaborator renames the component.
    const heading = editor.previousElementSibling?.querySelector('[role="textbox"], .scriptor-pageBody');
    const title = heading?.textContent.trim() || document.title.trim();
    const blocks = [];
    const table = 'table, [role="table"], [role="grid"]';
    for (const node of editor.querySelectorAll(".scriptor-paragraph, " + table)) {
      if (node.parentElement.closest(table)) continue;
      if (node.matches(table)) {
        const rows = Array.from(node.querySelectorAll('tr, [role="row"]'), row =>
          Array.from(row.querySelectorAll('td, th, [role="cell"], [role="gridcell"], [role="columnheader"]'), runs));
        if (rows.length) blocks.push({ rows });
      } else if (!node.querySelector(table)) {
        blocks.push(paragraph(node));
      }
    }
    if (!blocks.length || [...editor.querySelectorAll(".scriptor-pageFrame")].some(
      page => !page.querySelector(".scriptor-pageBody"))) return null;
    return { title: title.slice(0, 256), blocks };
  }

  let last = "";
  let timer;
  function publish() {
    timer = undefined;
    const editor = document.querySelector('main article [contenteditable="false"] > * + [role="textbox"]:has(.scriptor-pageFrame)');
    const doc = editor && snapshot(editor);
    const payload = doc && doc.blocks.length <= 1500 && JSON.stringify(doc);
    const message = payload && payload.length <= 512000 ? payload : "";
    if (message === last) return;
    last = message;
    window.chrome.webview.postMessage("component:" + message);
  }
  function schedule() {
    if (timer === undefined) timer = setTimeout(publish, 350);
  }
  function start() {
    new MutationObserver(schedule).observe(document.documentElement, {
      subtree: true, childList: true, characterData: true,
      attributes: true, attributeFilter: ["aria-checked", "aria-level", "href", "title"]
    });
    schedule();
  }
  if (document.body) start();
  else document.addEventListener("DOMContentLoaded", start, { once: true });
})();

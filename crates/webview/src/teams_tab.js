(() => {
  if (window !== window.top || location.origin !== "https://teams.cloud.microsoft") return;
  const expected = new URL(__TAB_URL__);
  let current;
  const matches = frame => {
    try {
      const url = new URL(frame.src);
      return url.origin === expected.origin && url.pathname === expected.pathname;
    } catch { return false; }
  };
  // Keep Teams as the parent of the live frame. Reparenting it restarts sign-in.
  const update = () => {
    const root = document.documentElement;
    if (!root) return;
    root.style.setProperty("visibility", "hidden", "important");
    const frame = Array.from(document.querySelectorAll("iframe[src]")).find(matches);
    if (frame === current) return;
    if (current) current.style.removeProperty("visibility");
    current = frame;
    if (!frame) return;
    for (let node = frame.parentElement; node; node = node.parentElement) {
      for (const name of ["transform","filter","perspective","contain","clip-path","will-change"]) {
        node.style.setProperty(name, name === "will-change" ? "auto" : "none", "important");
      }
      node.style.setProperty("overflow", "visible", "important");
    }
    const styles = {position:"fixed",inset:"0",width:"100vw",height:"100vh",
      "max-width":"none","max-height":"none",border:"0",margin:"0",visibility:"visible","z-index":"2147483647"};
    for (const [name,value] of Object.entries(styles)) frame.style.setProperty(name,value,"important");
  };
  new MutationObserver(update).observe(document,{subtree:true,childList:true,attributes:true,attributeFilter:["src"]});
  update();
  setTimeout(() => {
    if (!current) chrome.webview.postMessage("tab-unavailable");
  }, 45000);
})();

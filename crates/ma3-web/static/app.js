(() => {
  document.addEventListener("click", async (event) => {
    const button = event.target.closest("[data-copy]");
    if (!button) return;
    const text = button.getAttribute("data-copy") || "";
    try {
      await navigator.clipboard.writeText(text);
      const previous = button.textContent;
      button.textContent = button.getAttribute("data-copied") || "Copied";
      window.setTimeout(() => { button.textContent = previous; }, 1200);
    } catch (_error) {
      const range = document.createRange();
      range.selectNodeContents(button.previousElementSibling || button);
      const selection = window.getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
    }
  });

  document.addEventListener("submit", (event) => {
    const form = event.target;
    // htmx handles hx-confirm itself; avoid a second prompt.
    if (form.hasAttribute && form.hasAttribute("hx-confirm")) return;
    const submitter = event.submitter;
    const message = (submitter && submitter.getAttribute("data-confirm"))
      || (form.getAttribute && form.getAttribute("data-confirm"));
    if (message && !window.confirm(message)) {
      event.preventDefault();
    }
  }, true);

  // ⌘K / Ctrl+K (or "/") focuses the sidebar search.
  document.addEventListener("keydown", (event) => {
    const box = document.getElementById("sb-q");
    if (!box) return;
    const typing = /^(INPUT|TEXTAREA|SELECT)$/.test(document.activeElement && document.activeElement.tagName);
    if ((event.key === "k" && (event.metaKey || event.ctrlKey)) || (event.key === "/" && !typing)) {
      event.preventDefault();
      const toggle = document.getElementById("nav-toggle");
      if (toggle && window.matchMedia("(max-width: 860px)").matches) toggle.checked = true;
      box.focus();
      box.select();
    }
  });

  // Mark the current page in navigation (sidebar, tabs) without server state.
  const markCurrent = () => {
    const here = window.location.pathname;
    const params = new URLSearchParams(window.location.search);
    const links = document.querySelectorAll(".sb-nav a, .tabs-nav a, .site-nav nav a");
    let best = null;
    let bestScore = -1;
    links.forEach((link) => {
      const url = new URL(link.getAttribute("href"), window.location.origin);
      if (link.closest(".tabs-nav")) {
        if (url.pathname === here) link.setAttribute("aria-current", "page");
        return;
      }
      let score = -1;
      if (url.pathname === here) score = 100;
      else if (url.pathname !== "/" && here.startsWith(url.pathname + "/")) score = url.pathname.length;
      if (score < 0) return;
      for (const [key, value] of url.searchParams) {
        if (params.get(key) === value) score += 10;
        else score -= 50;
      }
      if (score > bestScore) { best = link; bestScore = score; }
    });
    if (best && bestScore >= 0) best.setAttribute("aria-current", "page");
  };
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", markCurrent);
  else markCurrent();
})();

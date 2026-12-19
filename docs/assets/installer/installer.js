(() => {
  const panel = document.getElementById("installer");
  if (!panel) return;

  const app = panel.querySelector("#installer-app");
  const distribution = panel.querySelector("#installer-distribution");
  const repo = panel.querySelector("#installer-repo");
  const download = panel.querySelector("#installer-download");
  const copy = panel.querySelector("#installer-copy");
  const status = panel.querySelector("#installer-status");
  const preview = panel.querySelector("#installer-preview");
  const readme = document.getElementById("installer-readme");
  const command = readme.querySelector("#installer-command");
  const template = document.getElementById("installer-template").textContent.trim() + "\n";

  let customDistribution = Boolean(distribution.value);

  function render(event) {
    const name = app.value.trim();
    if (event?.target === distribution) {
      customDistribution = Boolean(distribution.value.trim());
    } else if (!customDistribution) {
      distribution.value = name;
    }
    const project = distribution.value.trim() || name;
    const repository = repo.value.trim();
    distribution.placeholder = name || "myapp";

    // Match UMA's name restrictions before substituting anything into shell commands.
    const reserved = /^(?:root$|uma(?:-|$))/.test(name);
    const validName = /^[a-z][a-z0-9_-]{0,30}$/.test(name) && !reserved;
    const validProject = project.length <= 200 && /^[a-z0-9](?:[a-z0-9._-]*[a-z0-9])?$/i.test(project);
    const validRepo = /^[a-z0-9](?:[a-z0-9-]{0,37}[a-z0-9])?\/(?!\.{1,2}$)[a-z0-9_.-]{1,100}$/i.test(repository);
    const ready = validName && validProject;

    app.setAttribute("aria-invalid", Boolean(name) && !validName);
    distribution.setAttribute("aria-invalid", Boolean(project) && !validProject);
    repo.setAttribute("aria-invalid", Boolean(repository) && !validRepo);
    status.textContent = "";
    if (name && !validName) {
      status.textContent = reserved
        ? "UMA reserves root, uma and names starting with uma-."
        : "Start with a lowercase letter, then use a–z, 0–9, - or _ (31 characters maximum).";
    } else if (project && !validProject) {
      status.textContent = "Enter a valid PyPI distribution name.";
    } else if (repository && !validRepo) {
      status.textContent = "Use owner/repo, not a URL.";
    }

    download.disabled = copy.disabled = !ready;
    panel.querySelector("details").hidden = !ready;
    preview.textContent = ready ? template.replace("{{ app }}", name).replace("{{ distribution }}", project) : "";
    readme.hidden = !ready || !validRepo;
    command.textContent = readme.hidden ? "" : `curl -fsSL https://raw.githubusercontent.com/${repository}/HEAD/install.sh | sh`;
  }

  download.addEventListener("click", () => {
    const link = document.createElement("a");
    link.href = URL.createObjectURL(new Blob([preview.textContent], { type: "text/plain" }));
    link.download = "install.sh";
    link.click();
    setTimeout(() => URL.revokeObjectURL(link.href), 1000);
  });

  copy.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(preview.textContent);
      status.textContent = "Script copied.";
    } catch {
      panel.querySelector("details").open = true;
      status.textContent = "Clipboard unavailable. Copy the script from the preview.";
    }
  });

  panel.addEventListener("input", render);
  render();
  panel.hidden = false;
})();

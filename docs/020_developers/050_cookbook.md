# Cookbook

## Install your application with one command

Save the generated `install.sh` in your repository root. It installs UMA
if needed, then your package from PyPI. Updates use the configured source.

<noscript>Enable JavaScript to generate the installer.</noscript>

<div id="installer" hidden>
  <div class="installer-fields">
    <label>Application name
      <input id="installer-app" required value="myapp" placeholder="myapp" spellcheck="false" autocapitalize="off">
      <small>From <code>name</code> in <code>uma.yml</code></small>
    </label>
    <label>PyPI distribution
      <input id="installer-distribution" placeholder="myapp" spellcheck="false" autocapitalize="off">
      <small>Defaults to the application name</small>
    </label>
    <label>GitHub repository
      <input id="installer-repo" value="your-org/myapp" placeholder="owner/repo" spellcheck="false" autocapitalize="off">
      <small>Optional, for the README command</small>
    </label>
  </div>
  <div class="installer-actions">
    <button class="md-button md-button--primary" type="button" id="installer-download" disabled>Download install.sh</button>
    <button class="md-button" type="button" id="installer-copy" disabled>Copy script</button>
  </div>
  <div role="status" id="installer-status"></div>
  <details hidden>
    <summary>Preview install.sh</summary>
    <pre><code id="installer-preview"></code></pre>
  </details>
</div>

<div id="installer-readme" hidden markdown="1">

**Command for your README**

<pre><code id="installer-command"></code></pre>

To pass [settings](020_manifest.md#network), replace `| sh` with
`| sh -s -- --set network.port=8080`.

</div>

<script type="text/plain" id="installer-template">
--8<-- "docs/assets/installer/install.sh.in"
</script>

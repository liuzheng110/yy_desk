import test from "node:test";
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";

const config = JSON.parse(readFileSync(new URL("../../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
const tools = config.bundle.useLocalToolsDir
  ? join(resolve(process.env.CARGO_TARGET_DIR || "target"), ".tauri")
  : join(process.env.LOCALAPPDATA || "", "tauri");
const compiler = join(tools, "NSIS", "makensis.exe");

test(
  "NSIS replaces existing installations directly and retains MSI and downgrade maintenance",
  { skip: process.platform !== "win32" || !existsSync(compiler) },
  (t) => {
    const directory = mkdtempSync(join(tmpdir(), "myapp-nsis-maintenance-"));
    assert.equal(dirname(directory), resolve(tmpdir()));
    t.after(() => rmSync(directory, { recursive: true, force: true }));
    const template = readFileSync(new URL("../../src-tauri/windows/nsis/installer.nsi", import.meta.url), "utf8");
    const guard = template.match(
      / {2}; NSIS installations support[\s\S]*?(?= {2}; Reinstalling the same version)/,
    )?.[0];
    assert.ok(guard, "The existing-installation guard must be present before maintenance choices");
    const executable = join(directory, "guard.exe");
    const marker = join(directory, "result.txt");
    const script = join(directory, "guard.nsi");

    for (const allowDowngrades of [true, false]) {
      for (const wixMode of [0, 1]) {
        for (const comparison of [-1, 0, 1]) {
          // Execute the production NSIS guard in a silent harness that exits during initialization.
          writeFileSync(
            script,
            `Unicode true
SilentInstall silent
RequestExecutionLevel user
OutFile "${executable}"
!include LogicLib.nsh
!define ALLOWDOWNGRADES "${allowDowngrades}"
Var WixMode
Function .onInit
  FileOpen $0 "${marker}" w
  FileWrite $0 "skipped"
  FileClose $0
  StrCpy $WixMode ${wixMode}
  StrCpy $R0 ${comparison}
  Call MaintenanceGuard
  FileOpen $0 "${marker}" w
  FileWrite $0 "shown"
  FileClose $0
  Quit
FunctionEnd
Function MaintenanceGuard
${guard}
FunctionEnd
Section
SectionEnd
`,
          );
          const build = spawnSync(compiler, ["/V2", script], { encoding: "utf8", windowsHide: true });
          assert.equal(build.status, 0, build.stdout + build.stderr);
          const run = spawnSync(executable, [], { windowsHide: true, timeout: 15000 });
          assert.ifError(run.error);
          assert.equal(run.status, 2, "The harness must exit before installation starts");
          const shouldSkip = wixMode === 0 && (allowDowngrades || comparison !== -1);
          assert.equal(
            readFileSync(marker, "utf8"),
            shouldSkip ? "skipped" : "shown",
            `MSI=${wixMode}, comparison=${comparison}, allowDowngrades=${allowDowngrades}`,
          );
        }
      }
    }
  },
);

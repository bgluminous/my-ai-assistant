// Uses real Tauri CLI signatures with disposable test keys; no production keys or network.
import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtemp, readFile, writeFile, mkdir, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve, dirname } from "node:path";
import { execFileSync } from "node:child_process";
import { artifacts, buildManifest, validateManifest, verifyPackageFormat, verifySignature } from "../ci/updater-manifest.mjs";

function fixtureBytes(target, name) {
  let header = Buffer.alloc(0);
  if (target.endsWith("-appimage")) {
    header = Buffer.alloc(20);
    header.set([0x7f, 0x45, 0x4c, 0x46, 2, 1]);
    header.set([0x41, 0x49, 2], 8);
    header.writeUInt16LE(62, 18);
  } else if (target.endsWith("-deb")) header = Buffer.from("!<arch>\ndebian-binary");
  else if (target.endsWith("-rpm")) header = Buffer.from([0xed, 0xab, 0xee, 0xdb]);
  return Buffer.concat([header, Buffer.from(name)]);
}

test("real Tauri signatures, package-specific targets and immutable manifests", async () => {
  const root = await mkdtemp(join(tmpdir(), "maa-updater-test-"));
  const cli = resolve("node_modules/@tauri-apps/cli/tauri.js");
  const run = (...args) => execFileSync(process.execPath, [cli, "signer", ...args], { stdio: "pipe", windowsHide: true,
    env: { ...process.env, TAURI_SIGNING_PRIVATE_KEY_PASSWORD: "fixture-password" } });
  try {
    const key = join(root, "test.key");
    run("generate", "--ci", "-p", "fixture-password", "-w", key);
    const pubkey = (await readFile(`${key}.pub`, "utf8")).trim();
    const config = join(root, "config.json");
    await writeFile(config, JSON.stringify({ version: "1.3.0", plugins: { updater: { pubkey } } }));
    for (const platform of ["windows-x64", "macos-arm64", "linux-x64"]) {
      const dir = join(root, platform); await mkdir(dir);
      for (const [target, name] of Object.entries(artifacts(platform, "1.3.0"))) {
        const path = join(dir, name);
        await writeFile(path, fixtureBytes(target, name));
        run("sign", "-f", key, path);
      }
      const input = join(dir, "registration.json");
      await writeFile(input, JSON.stringify({ version: "1.3.0", changelog: "更新说明\n", extra: {
        updater: { manifestUrl: `https://github.com/bgluminous/my-ai-assistant/releases/download/v1.3.0/updater-${platform}.json` },
      } }));
      const manifest = await buildManifest(platform, dir, input, config);
      assert.equal(manifest.version, "1.3.0");
      if (platform === "linux-x64") {
        assert.deepEqual(artifacts(platform, "1.3.0"), {
          "linux-x86_64-appimage": "my-ai-assistant_1.3.0_amd64.AppImage",
          "linux-x86_64-deb": "my-ai-assistant_1.3.0_amd64.deb",
          "linux-x86_64-rpm": "my-ai-assistant-1.3.0-1.x86_64.rpm",
        });
        const wrong = structuredClone(manifest);
        wrong.platforms["linux-x86_64-rpm"] = wrong.platforms["linux-x86_64-deb"];
        assert.throws(() => validateManifest(wrong, platform, "1.3.0"), /E_MANIFEST_ASSET/);
        const deb = await readFile(join(dir, "my-ai-assistant_1.3.0_amd64.deb"));
        verifySignature(deb, manifest.platforms["linux-x86_64-deb"].signature, pubkey);
        assert.throws(() => verifyPackageFormat("linux-x86_64-appimage", deb), /E_PACKAGE_FORMAT/);
        assert.throws(() => verifyPackageFormat("linux-x86_64-rpm", deb), /E_PACKAGE_FORMAT/);
      }
      assert.deepEqual(await buildManifest(platform, dir, input, config), manifest);
      const manifestPath = join(dir, `updater-${platform}.json`);
      await writeFile(manifestPath, "{}");
      await assert.rejects(buildManifest(platform, dir, input, config), /E_MANIFEST_CONFLICT/);
      await writeFile(manifestPath, JSON.stringify(manifest, null, 2) + "\n");
      assert.throws(() => validateManifest({ ...manifest, version: "1.4.0" }, platform, "1.3.0"), /E_MANIFEST_IDENTITY/);
      const [target, name] = Object.entries(artifacts(platform, "1.3.0"))[0];
      const signature = manifest.platforms[target].signature;
      assert.throws(() => verifySignature(Buffer.from("tampered"), signature, pubkey), /E_SIGNATURE_INVALID/);
      assert.throws(() => validateManifest({ ...manifest, platforms: {} }, platform, "1.3.0"), /E_MANIFEST_IDENTITY/);
      await writeFile(join(dir, name), "tampered");
      await assert.rejects(buildManifest(platform, dir, input, config), /E_SIGNATURE_INVALID/);
      await rm(join(dir, `${name}.sig`));
      await assert.rejects(buildManifest(platform, dir, input, config), /ENOENT/);
    }
  } finally {
    assert.equal(dirname(root), resolve(tmpdir()));
    assert(root.includes("maa-updater-test-"));
    await rm(root, { recursive: true, force: true });
  }
});

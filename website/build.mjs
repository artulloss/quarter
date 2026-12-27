// Builds the website. No npm dependencies.
//
//   node website/build.mjs        # Quarter for the web, then website/dist
//   node website/build.mjs app    # only Quarter for the web (target/web/app)
//
// Needs the wasm32-unknown-unknown Rust target, wasm-bindgen-cli matching
// the wasm-bindgen version in Cargo.lock, and a clang that can compile C to
// wasm (SQLite and ring): Homebrew's llvm on macOS, the system clang on
// Linux. wasm-opt (binaryen) shrinks the module when it is on PATH.
//
// dist/ is static files: host it anywhere.
import { execFileSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { withSchema } from "./schema.mjs";

const root = fileURLToPath(new URL(".", import.meta.url));
const repo = join(root, "..");
const dist = join(root, "dist");
const target = "wasm32-unknown-unknown";
const appDir = join(repo, "target/web/app");

const wholeSite = process.argv[2] !== "app";
let page;
if (wholeSite) {
  // Before the long app build, so a broken FAQ stops it early.
  try {
    page = withSchema(readFileSync(join(root, "src/index.html"), "utf8"));
  } catch (e) {
    fail(e.message);
  }
}
buildApp();
if (wholeSite) {
  rmSync(dist, { recursive: true, force: true });
  cpSync(join(root, "src"), dist, { recursive: true });
  writeFileSync(join(dist, "index.html"), page);
  cpSync(appDir, join(dist, "app"), { recursive: true });
  for (const f of ["Inter-Regular.ttf", "Inter-Medium.ttf", "Inter-SemiBold.ttf", "Inter-LICENSE.txt"]) {
    cpSync(join(repo, "assets/fonts", f), join(dist, "fonts", f));
  }
  console.log(`built ${dist}`);
}

function buildApp() {
  const env = { ...process.env };
  const suffix = target.replaceAll("-", "_");
  if (!env[`CC_${suffix}`]) {
    // Apple's clang has no wasm backend; Homebrew's llvm does.
    for (const prefix of ["/opt/homebrew/opt/llvm", "/usr/local/opt/llvm"]) {
      if (existsSync(join(prefix, "bin/clang"))) {
        env[`CC_${suffix}`] = join(prefix, "bin/clang");
        env[`AR_${suffix}`] = join(prefix, "bin/llvm-ar");
        break;
      }
    }
    if (!env[`CC_${suffix}`] && process.platform === "darwin") {
      fail(`no clang with a wasm target: brew install llvm (or set CC_${suffix})`);
    }
  }

  const lock = readFileSync(join(repo, "Cargo.lock"), "utf8");
  const wanted = /name = "wasm-bindgen"\nversion = "([^"]+)"/.exec(lock)?.[1];
  let have;
  try {
    have = execFileSync("wasm-bindgen", ["--version"], { encoding: "utf8" }).trim().split(" ")[1];
  } catch {}
  if (have !== wanted) {
    fail(`wasm-bindgen ${have ?? "is not installed"}; Cargo.lock wants ${wanted}:\n` +
      `  cargo install wasm-bindgen-cli --version ${wanted} --locked`);
  }

  run("cargo", ["build", "--profile", "web", "--target", target, "-p", "quarter"], { cwd: repo, env });
  const wasm = join(repo, "target", target, "web/quarter.wasm");
  rmSync(appDir, { recursive: true, force: true });
  mkdirSync(appDir, { recursive: true });
  run("wasm-bindgen", ["--target", "web", "--no-typescript", "--remove-name-section", "--out-dir", appDir, wasm]);
  const out = join(appDir, "quarter_bg.wasm");
  let optimize = true;
  try {
    execFileSync("wasm-opt", ["--version"], { stdio: "ignore" });
  } catch {
    optimize = false;
    console.log("wasm-opt not found: skipping size optimization");
  }
  // -Oz twice reaches a few more size wins than once. --low-memory-unused is
  // sound for Rust (the stack sits below the data, so the lowest 1 KB is only
  // touched on stack overflow). Not --traps-never-happen: panic = "abort"
  // ends in a trap, and that flag would let binaryen delete the panic hook's
  // logging that runs just before it. No --all-features: wasm-opt then sticks
  // to the module's target_features section; with every feature on it emits
  // types browsers reject ("invalid heap type 'exact'").
  if (optimize) {
    run("wasm-opt", [
      "-Oz", "-Oz", "--low-memory-unused", "--strip-debug", "--strip-producers",
      out, "-o", out,
    ]);
  }
  const { size } = statSync(out);
  writeFileSync(join(appDir, "size.js"), `export default ${size};\n`); // for the download's progress
  console.log(`built ${appDir} (${(size / 1e6).toFixed(1)} MB wasm)`);
}

function run(cmd, args, opts = {}) {
  console.log(`> ${cmd} ${args.join(" ")}`);
  try {
    execFileSync(cmd, args, { stdio: "inherit", ...opts });
  } catch {
    fail(`${cmd} failed`);
  }
}

function fail(msg) {
  console.error(`build: ${msg}`);
  process.exit(1);
}

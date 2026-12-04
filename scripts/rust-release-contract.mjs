export const CRATES_IO_SOURCE = 'registry+https://github.com/rust-lang/crates.io-index';

export function cargoPackage(manifest) {
  const section = /^\[package\][ \t]*(?:#.*)?\r?\n([\s\S]*?)(?=^\[|$(?![\s\S]))/m.exec(manifest)?.[1];
  if (!section) throw new Error('Cargo.toml has no [package] section.');
  const field = (name) => new RegExp(`^${name}\\s*=\\s*"([^"\\r\\n]+)"`, 'm').exec(section)?.[1];
  const name = field('name');
  const version = field('version');
  if (!name || !version) throw new Error('Cargo.toml must declare its package name and version.');
  return { name, version };
}

export function cargoLockPackages(lock) {
  return lock.split(/^\[\[package\]\][ \t]*\r?$/m).slice(1).map((section) => {
    const block = section.split(/^\[/m, 1)[0];
    const field = (name) => new RegExp(`^${name} = "([^"\\r\\n]+)"$`, 'm').exec(block)?.[1];
    const name = field('name');
    const version = field('version');
    if (!name || !version) throw new Error('Cargo.lock contains an incomplete package block.');
    return { name, version, source: field('source') };
  });
}

// allowEngineGit admits only an immutable GitHub commit of carve-lang, which
// main may carry between releases; publish runs never pass it.
export function assertRegistryRustDependencies(manifest, lock, { allowEngineGit = false } = {}) {
  const root = cargoPackage(manifest);
  const enginePin = (name, source) => {
    if (!allowEngineGit || name !== 'carve-lang' || !source?.startsWith('git+')) return false;
    if (immutableGithubPin(source).repository !== 'markup-carve/carve-rs') {
      throw new Error('Rust engine Git source must be markup-carve/carve-rs.');
    }
    return true;
  };
  const nonRegistry = cargoLockPackages(lock)
    .filter(({ name, source }) => name !== root.name && source !== CRATES_IO_SOURCE && !enginePin(name, source))
    .map(({ name, source }) => `${name} (${source?.startsWith('git+') ? 'git' : source ? 'alternate registry' : 'path'})`);
  if (nonRegistry.length > 0) {
    throw new Error(`Rust release dependencies must use crates.io registry versions: ${nonRegistry.join(', ')}.`);
  }
}

export function assertExactEnginePin(manifest, lock) {
  const locked = cargoLockPackages(lock).filter(({ name, source }) => name === 'carve-lang' && source === CRATES_IO_SOURCE);
  if (locked.length === 0) throw new Error('Cargo.lock has no registry carve-lang package.');
  const dependencies = /^\[dependencies\][ \t]*(?:#.*)?\r?\n([\s\S]*?)(?=^\[|$(?![\s\S]))/m.exec(manifest)?.[1] ?? '';
  const direct = /^carve-lang = "=([0-9]+\.[0-9]+\.[0-9]+)"$/m.exec(dependencies)?.[1];
  const aliased = /^carve2 = \{ package = "carve-lang", version = "=([0-9]+\.[0-9]+\.[0-9]+)" \}$/m.exec(dependencies)?.[1];
  const pin = direct ?? aliased;
  if (!pin || !locked.some(({ version }) => version === pin)) {
    throw new Error(`Rust release must pin carve-lang = "=${locked.at(-1).version}" in Cargo.toml.`);
  }
}

export function immutableGithubPin(source) {
  if (!source.startsWith('git+')) throw new Error('Rust engine source is not a registry or Git source.');
  const hashAt = source.lastIndexOf('#');
  const revision = source.slice(hashAt + 1);
  const url = new URL(source.slice(4, hashAt));
  if (url.searchParams.has('branch') || url.searchParams.has('tag') || !url.searchParams.has('rev')) {
    throw new Error('Rust engine Git source must use an immutable rev, not a branch, tag or default branch.');
  }
  if (!/^[0-9a-f]{40}$/.test(revision) || url.searchParams.get('rev') !== revision) {
    throw new Error('Rust engine Git rev must be the full locked commit hash.');
  }
  if (url.protocol !== 'https:' || url.hostname !== 'github.com' || url.username || url.password
      || !/^\/[^/]+\/[^/]+$/.test(url.pathname)) {
    throw new Error('Rust engine Git source must be a GitHub HTTPS repository.');
  }
  return { repository: url.pathname.slice(1).replace(/\.git$/, ''), revision };
}

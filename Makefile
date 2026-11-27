WASM := target/wasm32-unknown-unknown/release/sonicast.wasm
PORT ?= 8000

# commit message for the git-* targets; override with MSG="..."
MSG ?= sonicast
export MSG

.PHONY: all wasm cli dist test test-rust test-cli test-wasm margins serve serve-https clean force-push git-commit git-add-commit git-force-push git-force-push-do lock tags tag untag push-tag push-untag push-tags pull-tags versions apply-versions push-versions

all: wasm

wasm: www/sonicast.wasm

www/sonicast.wasm: Cargo.toml Cargo.lock $(wildcard src/*.rs src/qr/*.rs)
	cargo build --release --target wasm32-unknown-unknown
	cp $(WASM) $@

# the terminal tool (target/release/sonicast)
CLI := target/release/sonicast
cli: $(CLI)

$(CLI): Cargo.toml Cargo.lock $(wildcard src/*.rs src/qr/*.rs src/bin/sonicast/*.rs)
	cargo build --release --features cli

# static site
PWA := www/index.html www/sw.js www/manifest.webmanifest www/icon.svg www/icon-192.png www/icon-512.png www/icon-maskable-512.png
dist: www/sonicast.wasm $(PWA)
	rm -rf dist && mkdir -p dist
	cp $(PWA) www/sonicast.wasm dist/
	touch dist/.nojekyll

test: test-rust test-cli test-wasm

test-rust:
	cargo test

# CLI end to end (WAV files, pipes, QR art); two at a time to keep memory in check
test-cli:
	cargo test --release --features cli --test cli -- --test-threads=2

test-wasm: www/sonicast.wasm
	node tests/wasm_ffi.mjs

margins:
	cargo run --release --example margins

serve: www/sonicast.wasm
	cd www && python3 -m http.server $(PORT)

# most devices need HTTPS for the mic and AudioWorklet
HTTPS_PORT ?= 8443
CERT := target/cert

$(CERT)/cert.pem:
	mkdir -p $(CERT)
	openssl req -x509 -newkey rsa:2048 -nodes -days 365 -subj /CN=sonicast \
	  -keyout $(CERT)/key.pem -out $(CERT)/cert.pem 2>/dev/null

serve-https: www/sonicast.wasm $(CERT)/cert.pem
	@echo "open on another device: https://$$(hostname -I | awk '{print $$1}'):$(HTTPS_PORT)/"
	python3 tools/serve_https.py $(CERT)/cert.pem $(CERT)/key.pem $(HTTPS_PORT)

clean:
	cargo clean
	rm -rf www/sonicast.wasm dist

# replace origin/main with local main, refusing if the remote moved since the last fetch
force-push:
	git push --force-with-lease=main:origin/main origin main

# amend the last commit's message: make git-commit [MSG="..."]  ($$MSG via the env, so quotes in it are safe)
git-commit:
	@test -n "$$MSG" || { echo 'usage: make git-commit MSG="message"'; exit 1; }
	git commit --amend -m "$$MSG"

# stage everything, then amend: make git-add-commit [MSG="..."]  (checks MSG before staging)
git-add-commit:
	@test -n "$$MSG" || { echo 'usage: make git-add-commit MSG="message"'; exit 1; }
	git add -A
	@$(MAKE) --no-print-directory git-commit

# Cargo.lock in step with Cargo.toml: restore it from the last commit if deleted (keeps the pinned
# dependency versions), then sync sonicast's own entry. Never upgrades dependencies.
lock:
	@if [ ! -f Cargo.lock ] && git cat-file -e HEAD:Cargo.lock 2>/dev/null; then git show HEAD:Cargo.lock > Cargo.lock; echo "restored Cargo.lock from the last commit"; fi
	@cargo update --workspace --offline -q 2>/dev/null || cargo update --workspace -q

# flatten all history into one commit with everything in the tree, then replace main on GitHub
#   make git-force-push [MSG="..."]
git-force-push: lock
	@test -n "$$MSG" || { echo 'usage: make git-force-push MSG="message"'; exit 1; }
	@git add -A
	@if [ "$$(git rev-parse HEAD)" = "$$(git rev-parse -q --verify origin/main)" ] && git diff --cached --quiet HEAD \
	   && [ "$$(git log -1 --format=%B HEAD)" = "$$MSG" ]; then echo "nothing to push: origin/main already has these files and message"; exit 0; fi; \
	 $(MAKE) --no-print-directory git-force-push-do

git-force-push-do:
	git reset --soft "$$(git rev-list --max-parents=0 HEAD)"
	@$(MAKE) --no-print-directory git-add-commit
	@$(MAKE) --no-print-directory force-push

# ── releases: versions.yaml says which commit each version is; tags and GitHub releases follow it ──
# iterate with `make git-force-push`; to release, add  X.Y.Z: {ref: main, notes: ...}  to versions.yaml, then:
#   make versions                    plan: what would change (read-only)
#   make apply-versions [PRUNE=1]    local: bump Cargo.toml, commit, tag, pin the entry to its commit
#   make push-versions  [PRUNE=1]    apply, then force-push main and the changed tags
# PRUNE=1 also deletes v* tags that aren't in versions.yaml.
versions:
	@tools/versions.py plan
apply-versions:
	@tools/versions.py apply $(if $(PRUNE),--prune)
push-versions:
	@tools/versions.py apply --push $(if $(PRUNE),--prune)

# ── tags: v<version> → a commit; the tag's message is the release notes ──
# local only:   tags · tag V= [REF=HEAD] [NOTES=] · untag V= · pull-tags [FORCE=1]
# GitHub:       push-tag V= · push-untag V= · push-tags   (the release workflow follows: builds, rebuilds or drops the release)
tags:
	@tools/tags.sh list
tag:
	@tools/tags.sh tag "$$V" "$$REF" "$$NOTES"
untag:
	@tools/tags.sh untag "$$V"
push-tag:
	@tools/tags.sh push "$$V"
push-untag:
	@tools/tags.sh push-untag "$$V"
push-tags:
	@tools/tags.sh push-all
pull-tags:
	@tools/tags.sh pull "$$FORCE"

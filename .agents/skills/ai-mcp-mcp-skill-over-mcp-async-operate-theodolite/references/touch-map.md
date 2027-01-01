# Touch map — ai-mcp-mcp-skill-over-mcp-async-operate-theodolite

What this skill touches across the estate, extracted from the
bundle's own text. Paths use $-variable form wherever a variable
form exists (path-variable convention, 2026-12-20) and are
machine-named (hatch / primo) where a concrete path remains.

mcp_servers:
  - theodolite
mcp_tools:
  - code_action_apply
  - edit_file
binaries:
  - theodolite
paths_read:
  - $HOME/.cargo/bin/bacon-ls (machine: per-machine binding)
  - $HOME/workspace/bin/primo-ssh (machine: hatch or primo (mirror trees exist on both))
  - $HOME/workspace/mcp-conformance-20261019/SERVERS.md (machine: hatch or primo (mirror trees exist on both))
  - $HOME/workspace/night-20261219/sections/GQ16-17.md (machine: hatch or primo (mirror trees exist on both))
  - $HOME/workspace/theodolite-rust-route-review-20261110/ (machine: hatch or primo (mirror trees exist on both))
  - $HOME/workspace/theodolite-python-tooling-20261222/RECORD.md (machine: hatch)
  - $HOME/workspace/theodolite-binary-restore-20261222/RECORD.md (machine: hatch)
  - $XDG_DATA_HOME/theodolite/bridge.toml (machine: per-machine binding)
  - $XDG_DATA_HOME/theodolite/bridge.toml (machine: primo)
  - /opt/theodolite/ (machine: primo)
  - /opt/theodolite/bin/theodolite (machine: primo)
  - /opt/theodolite/specs/ (machine: primo)
  - /opt/theodolite/specs/agent-card.json (machine: primo)
  - /opt/theodolite/specs/server.json (machine: primo)
paths_written:
  - $HOME/.GH/Qompass/theodolite (machine: hatch or primo (mirror trees exist on both))
  - $HOME/workspace/theodolite-rust-route-review-20261110/REVIEW.md (machine: hatch or primo (mirror trees exist on both))
  - /opt/theodolite (machine: primo)
processes_services:
  - none named in the bundle text
sibling_skills:
  - none named in the bundle text
external_services:
  - none named in the bundle text

provenance:
  generated_from: bundle text (text-extracted); skill was EXPLICIT tier in the 2026-12-20 census
  sources: SKILL.md, references/live-census-20261219.md, skill-card.md
  date: 2026-12-20
  verification: distilled from the bundle's existing explicit reference enumeration; checked against it 2026-12-20

provisioning:
  generated: 2026-12-20, skill-flakes tranche, from this map's binaries field
  rows:
    - binary: theodolite
      provisioned_by: mcp-server

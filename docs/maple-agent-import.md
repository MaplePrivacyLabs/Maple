# Maple Agent import

This is a September 2026 import record. For current Maple Work development
see the [component guide](../apps/maple-agent/AGENTS.md), the
[SDK consumer policy](sdk-publishing.md#consumer-version-policy) and
[Work updates](../apps/maple-agent/docs/updates.md).

## Preserved source boundary

The source is `benthecarman/maple-gpui` master at
`6bedcf938b41629fca375ec96caaf5b8ddccaf67`, captured September 8, 2026.
It contains 338 reachable commits and 161 files at the imported tip.

The unmodified import commit is
`b9530b0f1131be219371778e14180340cbfa7694`. Its first parent is Maple's
layout merge `abfa8685534c359949b1a8d1ef0c4c79e036261c`; its second parent is
the source master above. The imported `apps/maple-agent` tree exactly equals
the original root tree `feaa3bc67584d881aa5c85d742302afc52a620b4`.
Dependency, tooling, and update adaptations follow that separate boundary.

The import merge is retained in Maple's ancestry. Its separate source parent
preserves upstream history rather than flattening it into a squash commit.

## Integration

The import kept GPUI and Research in separate build graphs and retained
Research's GitHub Release identity. The original proposal to discover Agent
releases by tag has been superseded. Work uses signed feeds and builds against
the in-tree SDK and proxy.

## Upstream work at import

These branches were outside the captured master history. The table records
their status at import only.

| PR | Branch and dependency | Captured head | Follow-up |
| --- | --- | --- | --- |
| [31](https://github.com/benthecarman/maple-gpui/pull/31) | `terminal/spike-libghostty`, from master | `e0a0326652015f7903dacef580dfed209c88f540` | Replay first terminal slice if continued |
| [34](https://github.com/benthecarman/maple-gpui/pull/34) | `terminal/product-pane`, on 31 | `fbeb45d08c4b9f40b2da8809e8ee0f13aef54ec0` | Replay after 31 |
| [37](https://github.com/benthecarman/maple-gpui/pull/37) | `terminal/tabs`, on 34 | `6e2c674714308448d5bf83336088c68b850350a3` | Replay after 34 |
| [38](https://github.com/benthecarman/maple-gpui/pull/38) | `terminal/supervisor`, on 37 | `2745300a852009cdaeaf2e582d81875b16a4d68a` | Replay after 37 |
| [69](https://github.com/benthecarman/maple-gpui/pull/69) | Draft `feature/cpython-codemode` | `e087b1af4eb0e4f77c036b9fff2f7904a2e9c4f0` | Separate focused port |
| [2](https://github.com/benthecarman/maple-gpui/pull/2) | Draft `programmable-harness` | `653b95946bf391cc82998bcc6ca22fe40da577e9` | Historical conflicting draft; reassess individual slices against current master |

Direct new Agent work here and recheck each active branch's latest head with
its author before replaying. Prefix the intended
delta under `apps/maple-agent/` and review it against current code; do not
blindly merge an old root-layout branch. Keep the source repository and open
branches available until each item's disposition is recorded. Repository
archival or an upstream deprecation notice is a separate cutover step.

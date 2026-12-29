### ⚠️ 1 API change · 1 to review

#### API changes · since `main`

| Component | Change | Verdict | Bump |
|---|---|---|---|
| [`acme.shop/cart`](https://bit.cloud/acme/shop/cart) | `total` type changed: number → bigint | ⚠️ review | minor or major |

#### Affected

**Workspace** · nothing outside these changes uses them

<details><summary>Signature changes (1)</summary>

`acme.shop/cart` · `total`

```diff
- export const total: (items: Item[]) => number
+ export const total: (items: Item[]) => bigint
```

</details>


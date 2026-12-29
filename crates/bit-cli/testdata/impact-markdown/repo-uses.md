### 🔴 1 API change · 1 breaking (major)

#### API changes · since `main`

| Component | Change | Verdict | Bump |
|---|---|---|---|
| [`acme.shop/price`](https://bit.cloud/acme/shop/price) | `legacyTotal` export removed | 🔴 breaking | **major** |

#### Affected

🔴 **Breaks [acme/drone](https://github.com/acme/drone)** · 2 uses

- `legacyTotal` was removed · 2 uses: [`src/order.ts:3`](https://github.com/acme/drone/blob/0123456789abcdef/src/order.ts#L3), [`src/order.ts:14`](https://github.com/acme/drone/blob/0123456789abcdef/src/order.ts#L14)

✅ **`../storefront`** doesn't import what changed

⚠️ **`git@example.com:acme/private.git`** couldn't be read: couldn't clone git@example.com:acme/private.git

**Workspace** · nothing outside these changes uses them

<details><summary>Signature changes (1)</summary>

`acme.shop/price` · `legacyTotal`

```diff
- export function legacyTotal(): number
```

</details>


### 🟢 2 API changes · 2 features (minor)

#### API changes · since `main`

| Component | Change | Verdict | Bump |
|---|---|---|---|
| [`acme.shop/cart`](https://bit.cloud/acme/shop/cart) | `Cart.clear` function added | 🟢 feature | minor |
|  | `applyCoupon` function added | 🟢 feature |  |

#### Affected

**Workspace** · nothing outside these changes uses them

<details><summary>Signature changes (2)</summary>

`acme.shop/cart` · `Cart.clear`

```diff
+ clear(): void
```

`acme.shop/cart` · `applyCoupon`

```diff
+ export function applyCoupon(code: string): void
```

</details>


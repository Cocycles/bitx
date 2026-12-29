### 🔴 3 API changes · 2 breaking (major)

#### API changes · since `main`

| Component | Change | Verdict | Bump |
|---|---|---|---|
| [`acme.shop/cart`](https://bit.cloud/acme/shop/cart) | `formatPrice` required parameter `currency` added | 🔴 breaking | **major** |
|  | `applyCoupon` function added | 🟢 feature |  |
| [`acme.shop/price`](https://bit.cloud/acme/shop/price) | `legacyTotal` export removed | 🔴 breaking | **major** |

#### Affected

**Bit Cloud** · 3 components use these changes

- `acme.shop` (your scope) · 1: [`checkout`](https://bit.cloud/acme/shop/checkout)
- `acme.billing` · 2: [`invoice`](https://bit.cloud/acme/billing/invoice), [`receipt`](https://bit.cloud/acme/billing/receipt)

<details><summary>Signature changes (3)</summary>

`acme.shop/cart` · `formatPrice`

```diff
- export function formatPrice(amount: number): string
+ export function formatPrice(amount: number, currency: string): string
```

`acme.shop/cart` · `applyCoupon`

```diff
+ export function applyCoupon(code: string): void
```

`acme.shop/price` · `legacyTotal`

```diff
- export function legacyTotal(): number
```

</details>


### 🔴 2 API changes · 1 breaking (major)

#### API changes · since `main`

| Component | Change | Verdict | Bump |
|---|---|---|---|
| [`acme.shop/types`](https://bit.cloud/acme/shop/types) | `Box<T>` type parameter `U` added without a default to Box&lt;T&gt; | 🔴 breaking | **major** |
|  | ``tick`s`` a \| b \* c \[x\] | 🟢 feature |  |

#### Affected

**Workspace** · nothing outside these changes uses them

<details><summary>Signature changes (2)</summary>

`acme.shop/types` · `Box<T>`

```diff
- export type Box<T> = { value: T | null }
+ export type Box<T, U> = { value: T | U }
```

`acme.shop/types` · ``tick`s``

```diff
+ export const tick`s = `a` | `b`
```

</details>


Count each checkout once, even if the customer tries a second card. Use the checkout ID to match the first step to a paid order.

```mermaid
flowchart LR
  A[Checkout started] --> B[Payment attempted]
  B --> C[Order paid]
  B --> D[Card declined]
  D --> B
```

## Completion rate

Divide paid checkouts by all checkouts started in the same hour. Allow 24 hours for a customer to finish.

```math
\text{Completion rate} = \frac{\text{Paid checkouts}}{\text{Checkouts started}} \times 100\%
```

If 80 of 100 checkouts lead to a paid order, the rate is 80%. Exclude staff test orders from both counts.

For [[spring-launch]], Priya will mark each hour as provisional until the next day. A late receipt does not change the payment status.

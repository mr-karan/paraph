Use this check when a customer reports a missing order email or the oldest job is more than five minutes late. Start with the order ID from support.

## Find the missing receipt

1. Check that the order was paid. Look for a delivery recorded by the mail provider.
2. Check the worker logs for the same order ID.
3. If the provider accepted the message, send support the delivery time. Do not resend it.

```sh
journalctl -u email-worker --since "2 hours ago" | grep -F "$ORDER_ID"
```

## Replay a job

1. Run a dry run for the order. Confirm the recipient and the order ID.
2. Replay only if the provider has no record of the receipt. Use the original order ID as the idempotency key.
3. Check the provider again. Record the delivery time in the incident log.

```sh
fernway receipts replay --order "$ORDER_ID" --dry-run
fernway receipts replay --order "$ORDER_ID" --confirm
```

If several receipts are missing, page Samir before replaying a batch. See [[incident-review]] for the November outage and [[jobs-rfc]] for the queue change.

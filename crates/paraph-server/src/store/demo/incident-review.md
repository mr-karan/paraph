On 18 November, 312 customers paid for plants but never got an order email. Their orders were safe in Postgres. We sent the missing receipts that afternoon.

## Timeline

| Time (UTC) | Event |
| --- | --- |
| 10:05 | A Redis node restarted during a sale. |
| 12:05 | Two customers asked support to confirm their orders. |
| 12:18 | Priya found 312 paid orders with no email receipt. |
| 12:42 | Samir replayed the missing jobs. |
| 13:06 | The mail provider confirmed all 312 deliveries. |

## What went wrong

Checkout saved the order and queued the email in separate systems. Redis came back without the last batch of jobs. We watched the error rate on the workers, so an empty queue looked healthy.

Most orders contained one plant. A quarter included a pot. Maya used this mix to test the queue in [[jobs-rfc]].

## Follow-up

- [x] Samir wrote the recovery steps in [[oncall-runbook]].
- [ ] Priya will compare paid orders with receipts every five minutes.
- [ ] Maya will move the queue into the order transaction.

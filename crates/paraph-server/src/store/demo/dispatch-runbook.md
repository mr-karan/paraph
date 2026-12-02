Use this check when dispatch reports a missing morning digest. Start with the depot code from the shift log.

```sql
SELECT route, received_at
FROM overnight_counts
WHERE depot = 'river-street'
ORDER BY received_at DESC;
```

Compare the newest row with the cutoff in [[queue-rfc]]. If no rows arrived, call the duty supervisor for the paper count. Record the missing route and time in the shift log before handing over.

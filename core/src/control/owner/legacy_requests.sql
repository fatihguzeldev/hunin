UPDATE control_requests
SET result = json_object(
    'owner_liveness', 'unknown',
    'reason', 'this request predates execution-owner tracking'
)
WHERE state IN ('accepted', 'dispatched') AND result IS NULL;

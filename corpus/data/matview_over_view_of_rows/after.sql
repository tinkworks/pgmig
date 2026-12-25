-- Division by zero when the materialized view was filled before the rows changed.
SELECT 1 / (CASE WHEN (SELECT label FROM stored) = 'after' THEN 1 ELSE 0 END);

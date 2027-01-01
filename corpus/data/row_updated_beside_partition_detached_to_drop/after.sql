-- Division by zero when the row was lost instead of moved to p_2.
SELECT 1 / count(*) FROM p_2 WHERE id = 1 AND note = 'kept';

-- Division by zero when the row was dropped with t_1 instead of moved to t_rest.
SELECT 1 / count(*) FROM t_rest WHERE id = 3 AND note = 'kept';

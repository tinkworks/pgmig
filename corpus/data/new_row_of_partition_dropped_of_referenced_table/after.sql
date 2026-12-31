-- Division by zero when the new row left with t_1.
SELECT 1 / count(*) FROM t_rest WHERE id = 3;

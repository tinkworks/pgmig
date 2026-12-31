-- Division by zero when a row left with t_1, or one that stays was changed.
SELECT 1 / (count(*) = 4)::int FROM t WHERE (id, note) IN ((1, 'new'), (2, 'same'), (3, 'more'), (500, 'rest'));

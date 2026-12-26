DO $$
BEGIN
  IF (SELECT count(*) FROM public.parcels
      WHERE (weight).amount = 1.5 AND (weight).unit = 'kg' AND (weight).note = 'a "b", c'
        AND (history[1]).amount = 2 AND (history[1]).unit = 'lb' AND (history[1]).note IS NULL) <> 1 THEN
    RAISE EXCEPTION 'the values did not survive';
  END IF;
END $$;

{
  my(f = 5040);
  for(n = 8, 50000,
    f *= n;
    if(issquare(f + 1),
      print("HIT_CONFIRMED | id=brocard-ramanujan | pts=60 | n=", n);
    );
    if(n % 2000 == 0, print("GP_PROGRESS | task=brocard | n=", n));
  );
}

{
  my(cnt = 0);
  forprime(p = 3512, 200000000,
    if(Mod(2, p^2)^(p-1) == 1,
      print("HIT_CONFIRMED | id=wieferich-prime | pts=50 | p=", p);
    );
    if(Mod(3, p^2)^(p-1) == 1 && p != 11 && p != 1006003,
      print("HIT_CONFIRMED | id=mirimanoff-prime | pts=50 | p=", p);
    );
    cnt++;
    if(cnt % 500000 == 0, print("GP_PROGRESS | task=wieferich_mirimanoff | p=", p));
  );
}

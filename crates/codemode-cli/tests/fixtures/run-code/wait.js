// C-17 wait: 약 2.5초 바쁜 대기 뒤 "waited"를 돌려준다(엔진 4초 중단·Host 5초 deadline 안). 드라이브 변경 시험(regate drive-change)의 창이다.
const end = Date.now() + 2500;
while (Date.now() < end) {}
"waited";

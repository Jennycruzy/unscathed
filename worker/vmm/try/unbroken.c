// Run inside a machine that is set back to states it had: does work whose
// result it knows, and says when any of it comes out otherwise. Seven threads:
// sums over integers and floating point, the clocks, short sleeps, pages written
// and read back at once, writes to the disk read back past the page cache, and answers to the host by UDP. Given
// an address and a port, an eighth sends the host numbered datagrams there.
// Usage: unbroken DIRECTORY [ADDRESS PORT], the directory on the disk to write to.
// UNBROKEN_LATE_MS is how late a sleep may end, 1000 unless given: a machine set
// back loses the time since the state it is set back to.
// UNBROKEN_APART_US is how long the disk is left alone after each round, none
// unless given: for a pool that gets no segment back and would be full.
#define _GNU_SOURCE
#include <errno.h>
#include <fcntl.h>
#include <pthread.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <stddef.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/resource.h>
#include <sys/socket.h>
#include <time.h>
#include <unistd.h>
#include <arpa/inet.h>
#include <x86intrin.h>

#define PORT 7
#define PIECE 65536
#define SECOND 1000000000ULL

/* What the host is answered, each a little-endian u64: tests/step_back.rs
 * reads them in this order. */
struct told {
	uint64_t asked, marked, broken, sums, clocks, sleeps, disk, now, late, gap;
};

static _Atomic uint64_t marked, broken, sums, clocks, sleeps, disk, late, gap;
static uint64_t latest = SECOND;
static unsigned int apart;

static void wrong(const char *format, ...)
{
	char line[256];
	va_list values;

	if (atomic_fetch_add(&broken, 1) >= 20)
		return;
	va_start(values, format);
	vsnprintf(line, sizeof(line), format, values);
	va_end(values);
	printf("unbroken: BROKEN: %s\n", line);
	fflush(stdout);
}

static uint64_t at(clockid_t clock)
{
	struct timespec time;

	clock_gettime(clock, &time);
	return time.tv_sec * SECOND + time.tv_nsec;
}

/* The spinning threads leave the processor to those that wait. */
static void aside(void)
{
	setpriority(PRIO_PROCESS, gettid(), 10);
}

/* Each round's sums start from a seed and end at a value the first round
 * found: any register, integer or floating point, that is not what it was
 * changes it. noipa has the compiler do each round's sums, not the first's
 * alone. */
__attribute__((noipa)) static uint64_t whole(uint64_t seed)
{
	uint64_t a = seed, b = ~seed, c = seed * 3, d = 1;

	for (int i = 0; i < 20000; i++) {
		a ^= a << 13; a ^= a >> 7; a ^= a << 17;
		b = b * 6364136223846793005ULL + 1442695040888963407ULL;
		c += a ^ b;
		d = (d << 5 | d >> 59) + c;
	}
	return a ^ b ^ c ^ d;
}

__attribute__((noipa)) static double parts(double seed)
{
	double a = seed, b = 1 / seed, c = 0.5, d = 0;

	for (int i = 0; i < 20000; i++) {
		a = a * 0.999999 + 0.000001;
		b = b * 1.0000001 - 0.0000001;
		c = c * 0.5 + a * b;
		d += c - a;
	}
	return a + b + c + d;
}

static void *summing(void *unused)
{
	uint64_t first = whole(88172645463325252ULL);
	double second = parts(1.25);

	(void)unused;
	aside();
	for (;;) {
		uint64_t now = whole(88172645463325252ULL);
		double also = parts(1.25);

		if (now != first)
			wrong("a sum is %llx where it was %llx", (unsigned long long)now, (unsigned long long)first);
		if (memcmp(&also, &second, sizeof(also)))
			wrong("a sum is %.17g where it was %.17g", also, second);
		atomic_fetch_add(&sums, 1);
	}
	return NULL;
}

/* No clock may read less than it did. */
static void *watching(void *unused)
{
	static const struct { clockid_t clock; const char *name; } all[] = {
		{ CLOCK_MONOTONIC, "CLOCK_MONOTONIC" },
		{ CLOCK_MONOTONIC_RAW, "CLOCK_MONOTONIC_RAW" },
		{ CLOCK_BOOTTIME, "CLOCK_BOOTTIME" },
		{ CLOCK_REALTIME, "CLOCK_REALTIME" },
	};
	uint64_t last[4] = { 0 }, counter = 0;

	(void)unused;
	aside();
	for (;;) {
		uint64_t counted = __rdtsc();

		if (counted < counter)
			wrong("the TSC reads %llu after %llu", (unsigned long long)counted, (unsigned long long)counter);
		counter = counted;
		for (int i = 0; i < 4; i++) {
			uint64_t now = at(all[i].clock);

			if (now < last[i])
				wrong("%s goes back %llu ns", all[i].name, (unsigned long long)(last[i] - now));
			if (i == 0 && last[i] && now - last[i] > gap)
				gap = now - last[i];
			last[i] = now;
		}
		atomic_fetch_add(&clocks, 1);
	}
	return NULL;
}

/* A sleep ends no sooner than asked, and within a second of it, or what the
 * machine may lose at once: a timer that was lost ends it never. */
static void *sleeping(void *unused)
{
	(void)unused;
	for (;;) {
		struct timespec asked = { .tv_nsec = 1000000 };
		uint64_t from = at(CLOCK_MONOTONIC), took;

		while (nanosleep(&asked, &asked) && errno == EINTR)
			;
		took = at(CLOCK_MONOTONIC) - from;
		if (took < 1000000)
			wrong("a sleep of 1 ms ended after %llu ns", (unsigned long long)took);
		if (took > latest)
			wrong("a sleep of 1 ms ended after %llu ms", (unsigned long long)took / 1000000);
		if (took > late)
			late = took;
		atomic_fetch_add(&sleeps, 1);
	}
	return NULL;
}

static void fill(uint64_t *piece, uint64_t round)
{
	for (uint64_t i = 0; i < PIECE / 8; i++)
		piece[i] = (round << 20 | i) * 0x9e3779b97f4a7c15ULL;
}

/* Says where what was read is not what round wrote, of which round it is
 * instead, and whether it reads so again: from the disk, and as it lies. */
static void otherwise(int file, off_t at, uint64_t round, const uint64_t *wanted, uint64_t *got)
{
	const uint64_t back = 0xf1de83e19937733dULL; /* of fill's, modulo 2^64 */
	int first = -1, last = 0, many = 0, again = 0;
	uint64_t of = 0;

	for (int i = 0; i < PIECE / 8; i++) {
		if (got[i] == wanted[i])
			continue;
		if (first < 0) {
			first = i;
			of = got[i] * back;
		}
		last = i;
		many++;
	}
	if (pread(file, got, PIECE, at) == PIECE)
		again = memcmp(wanted, got, PIECE) != 0;
	wrong("round %llu reads back otherwise: %d words from %d to %d, the first of round %llu, its word %llu; read again %s",
	      (unsigned long long)round, many, first, last, (unsigned long long)(of >> 20),
	      (unsigned long long)(of & 0xfffff), again ? "the same" : "right");
}

static void *writing(void *directory)
{
	char path[256];
	uint64_t *piece, *read_back, *wanted;
	int file;

	if (posix_memalign((void **)&piece, 4096, PIECE) || posix_memalign((void **)&read_back, 4096, PIECE) ||
	    posix_memalign((void **)&wanted, 4096, PIECE))
		abort();
	snprintf(path, sizeof(path), "%s/unbroken.written", (char *)directory);
	file = open(path, O_RDWR | O_CREAT | O_TRUNC | O_DIRECT, 0600);
	if (file < 0) {
		wrong("%s: %s", path, strerror(errno));
		return NULL;
	}
	for (uint64_t round = 1;; round++) {
		off_t to = round % 64 * PIECE, from = (round + 1) % 64 * PIECE;

		fill(piece, round);
		if (pwrite(file, piece, PIECE, to) != PIECE || fsync(file))
			wrong("a write to the disk: %s", strerror(errno));
		if (pread(file, read_back, PIECE, to) != PIECE || memcmp(piece, read_back, PIECE))
			otherwise(file, to, round, piece, read_back);
		/* And the oldest piece still there, written 63 rounds ago. */
		if (round >= 64) {
			fill(wanted, round - 63);
			if (pread(file, read_back, PIECE, from) != PIECE || memcmp(wanted, read_back, PIECE))
				otherwise(file, from, round - 63, wanted, read_back);
		}
		atomic_fetch_add(&disk, 1);
		if (apart)
			usleep(apart);
	}
	return NULL;
}

#define RE_READ 64

/* Writes one number over pages of its own and reads each back, again and again.
 * A machine that ran on with a page as it was before it last wrote it would read
 * an older one. Said on the console at once: what is counted in memory is
 * forgotten as the machine goes back, and what the console was given is not. */
static void *rereading(void *nothing)
{
	volatile uint64_t *pages = NULL;

	(void)nothing;
	if (posix_memalign((void **)&pages, 4096, RE_READ * 4096))
		abort();
	for (register uint64_t round = 1;; round++) {
		struct timespec apart = { .tv_nsec = 200000 };

		for (int i = 0; i < RE_READ; i++)
			pages[i * 512] = round;
		for (int i = 0; i < RE_READ; i++) {
			uint64_t read = pages[i * 512];

			if (read != round)
				wrong("a page reads %llu just after %llu was written to it",
				      (unsigned long long)read, (unsigned long long)round);
		}
		nanosleep(&apart, NULL);
	}
	return NULL;
}

/* What a numbered datagram starts with, each a little-endian u64; the rest of
 * it, whose length is of its number, is filled from the number. The number is
 * counted here, in the machine's memory: a machine set back sends again the
 * numbers it sent since, so that a host that got one from before gets it twice.
 * The clock is not set back, and tells the two apart. */
struct numbered {
	uint64_t number, marked, broken, now;
	uint8_t rest[1200];
};

static void *numbering(void *to)
{
	int host = socket(AF_INET, SOCK_DGRAM, 0);
	struct numbered next = { 0 };

	if (host < 0 || connect(host, to, sizeof(struct sockaddr_in))) {
		wrong("the numbered datagrams: %s", strerror(errno));
		return NULL;
	}
	for (;;) {
		struct timespec apart = { .tv_nsec = 1000000 };

		for (int i = 0; i < 4; i++) {
			size_t length = ++next.number * 37 % sizeof(next.rest);

			next.marked = marked;
			next.broken = broken;
			next.now = at(CLOCK_MONOTONIC);
			for (size_t j = 0; j < length; j++)
				next.rest[j] = next.number + j;
			length += offsetof(struct numbered, rest);
			if (send(host, &next, length, 0) != (ssize_t)length)
				wrong("datagram %llu is not sent: %s", (unsigned long long)next.number, strerror(errno));
		}
		nanosleep(&apart, NULL);
	}
	return NULL;
}

/* Answers each datagram of the host's: two u64, what it asks (sent back) and,
 * if not 0, a number to remember. */
static void answering(void)
{
	struct sockaddr_in here = { .sin_family = AF_INET, .sin_port = htons(PORT) };
	int host = socket(AF_INET, SOCK_DGRAM, 0);

	if (host < 0 || bind(host, (struct sockaddr *)&here, sizeof(here))) {
		wrong("the UDP port: %s", strerror(errno));
		return;
	}
	printf("unbroken: running\n");
	fflush(stdout);
	for (;;) {
		struct sockaddr_in asker;
		socklen_t length = sizeof(asker);
		uint64_t asked[2];
		struct told told;

		if (recvfrom(host, asked, sizeof(asked), 0, (struct sockaddr *)&asker, &length) != sizeof(asked))
			continue;
		if (asked[1])
			marked = asked[1];
		told = (struct told){ asked[0], marked, broken, sums, clocks, sleeps, disk,
				      at(CLOCK_MONOTONIC), late, gap };
		sendto(host, &told, sizeof(told), 0, (struct sockaddr *)&asker, length);
	}
}

int main(int count, char **arguments)
{
	static struct sockaddr_in to = { .sin_family = AF_INET };
	pthread_t thread;

	if (count != 2 && (count != 4 || !inet_aton(arguments[2], &to.sin_addr))) {
		fprintf(stderr, "usage: unbroken DIRECTORY [ADDRESS PORT]\n");
		return 2;
	}
	if (count == 4)
		to.sin_port = htons(atoi(arguments[3]));
	if (getenv("UNBROKEN_LATE_MS"))
		latest = strtoull(getenv("UNBROKEN_LATE_MS"), NULL, 10) * 1000000ULL;
	if (getenv("UNBROKEN_APART_US"))
		apart = strtoul(getenv("UNBROKEN_APART_US"), NULL, 10);
	if (pthread_create(&thread, NULL, summing, NULL) || pthread_create(&thread, NULL, watching, NULL) ||
	    pthread_create(&thread, NULL, sleeping, NULL) ||
	    pthread_create(&thread, NULL, rereading, NULL) ||
	    pthread_create(&thread, NULL, writing, arguments[1]) ||
	    (count == 4 && pthread_create(&thread, NULL, numbering, &to))) {
		perror("a thread");
		return 1;
	}
	answering();
	return 1;
}

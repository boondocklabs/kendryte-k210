# Read-only MaixPy probe. Do not read RXDATA: that consumes console bytes.
import os
import uctypes
from Maix import freq
from board import board_info


def read32(address):
    return uctypes.struct(address, {'value': uctypes.UINT32}, uctypes.NATIVE).value


print('IDENTITY', os.uname())
print('FREQUENCIES_MHZ', freq.get())
pll = read32(0x50440008)
select = read32(0x50440020)
print('SYSCTL_PLL0', hex(pll))
print('SYSCTL_CLK_SEL0', hex(select))
print('SYSCTL_CLK_EN_CENT', hex(read32(0x50440028)))
print('SYSCTL_CLK_EN_PERI', hex(read32(0x5044002c)))
source = 26000000
if select & 1:
    if not pll & (1 << 23):
        source = source * (((pll >> 4) & 63) + 1) // ((pll & 15) + 1) // (((pll >> 10) & 15) + 1)
    source = source // (2 << ((select >> 1) & 3))
print('DECODED_CPU_HZ', source)
print('UARTHS_DIV', read32(0x38000018))
print('UARTHS_TXCTRL', hex(read32(0x38000008)))
for pad in range(48):
    config = read32(0x502b0000 + 4 * pad)
    function = config & 255
    if function in (18, 19) or 24 <= function <= 55 or pad in (12, 13, 14):
        print('FPIOA', pad, 'FUNCTION', function, 'CONFIG', hex(config))
for offset, name in ((0, 'INPUT_VAL'), (4, 'INPUT_EN'), (8, 'OUTPUT_EN'), (12, 'OUTPUT_VAL'), (0x38, 'IOF_EN'), (0x40, 'OUTPUT_XOR')):
    print('GPIOHS_' + name, hex(read32(0x38001000 + offset)))

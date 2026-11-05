# Initialize the Dock's standard panel using its installed MaixPy driver,
# then inspect the LCD bus configuration. No files or flash are changed.
import lcd
import uctypes
lcd.init()
lcd.clear(lcd.BLACK)
lcd.draw_string(16, 16, 'LCD reference: Maix Dock', lcd.WHITE, lcd.BLACK)
print('LCD_SIZE', lcd.width(), lcd.height())
def r(address):
    return uctypes.struct(address, {'v': uctypes.UINT32}, uctypes.NATIVE).v
for address in (0x50440008, 0x50440020, 0x5044003c, 0x50440054, 0x5044006c, 0x52000000, 0x52000014, 0x520000f4, 0x52000118):
    print('REGISTER', hex(address), hex(r(address)))
for pad in range(36, 40):
    print('LCD_PAD', pad, hex(r(0x502b0000 + 4 * pad)))

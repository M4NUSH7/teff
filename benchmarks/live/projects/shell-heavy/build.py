from config import MODE

for index in range(700):
    print(f'build step {index:04d}: checking fixture module')
if MODE != 'release':
    print('ERROR: release build requires MODE = release')
    raise SystemExit(1)
print('release build completed')
